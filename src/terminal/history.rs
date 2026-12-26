//! Built-in CLI command history search with zero-latency FZF matching engine.
//!
//! Provides the exact same search power and syntax as `fzf --scheme=history`:
//! - Multi-word AND matching (terms separated by space)
//! - Exact substring match: `'pattern` or `"pattern"`
//! - Prefix exact match: `^pattern`
//! - Suffix exact match: `pattern$`
//! - Inverse / negation: `!pattern`, `!'exact`, `!^prefix`, `!suffix$`
//! - Fuzzy subsequence match: `pattern`
//! - Smart-case sensitivity (case-insensitive unless an uppercase char is used)
//! - Toggle sort modes: Relevance (best score) vs Recency (chronological)
//! - Real-time in-session command recording (searches commands run seconds ago)
//! - Deletion of history entries (`Shift+Delete` / `Ctrl+D`)
//!
//! Zero shell plugins required; works natively in any shell (zsh, bash, fish, sh).

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;
use std::sync::{Arc, mpsc::{self, Receiver, SyncSender}};

/// Maximum number of unique history commands to keep in memory.
const MAX_HISTORY_ITEMS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    Relevance,
    Recency,
}

impl SortMode {
    pub fn label(self) -> &'static str {
        match self {
            SortMode::Relevance => "Relevance",
            SortMode::Recency => "Recent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FzfTerm {
    /// Exact substring match: `'pattern`
    Exact(String),
    /// Prefix match: `^pattern`
    Prefix(String),
    /// Suffix match: `pattern$`
    Suffix(String),
    /// Inverse match: `!pattern` (does not contain pattern)
    Inverse(String),
    /// Inverse prefix match: `!^pattern` (does not start with pattern)
    InversePrefix(String),
    /// Inverse suffix match: `!pattern$` (does not end with pattern)
    InverseSuffix(String),
    /// Fuzzy subsequence match: `pattern`
    Fuzzy(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchResult {
    /// Index into `HistoryStore::items`.
    pub item_index: usize,
    /// Sorting score (higher = better match).
    pub score: i32,
    /// Character indices in the command string that matched positive query terms.
    pub match_indices: Vec<usize>,
}

/// What a deletion that met no I/O error left behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionNotice {
    /// None of the files Litty reads held the command. It may still be in a file
    /// Litty does not know, or in the memory of a shell that saves it later.
    NotFound,
    /// A history file that deletions do not touch still holds the command.
    StillElsewhere,
    /// The history file of the running shell still holds the command: it is a link
    /// to another shell's file, which deletions do not touch.
    LinkedElsewhere,
    /// Several deletions with different outcomes.
    Both,
}

impl DeletionNotice {
    /// Combine the outcomes of several deletions, so that none hides another.
    /// `None` is a complete deletion.
    pub fn merge(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) if a != b => Some(Self::Both),
            _ => a.or(b),
        }
    }

    /// Never names the command: it may be a password.
    pub const fn text(self) -> &'static str {
        match self {
            DeletionNotice::NotFound => "Not found in the files Litty reads; your shell may save it",
            DeletionNotice::StillElsewhere => "Another history file still has deleted commands",
            DeletionNotice::LinkedElsewhere => "Still in your history file: it links to another shell's",
            DeletionNotice::Both => "Some deleted commands are still in a file or may be saved",
        }
    }
}

/// Commands loaded from the shell history files plus those run in this session.
/// Headless: it holds no popup state, so it can be filtered and edited without a UI.
#[derive(Debug, Default)]
pub struct HistoryStore {
    /// Unique commands, newest first.
    pub items: VecDeque<String>,
    pub session_commands: VecDeque<String>,
    worker: Option<HistoryWorker>,
    revision: u64,
    error: Option<&'static str>,
    notice: Option<DeletionNotice>,
    /// Deletions whose result `poll` has not read yet.
    pending_deletions: usize,
}

impl HistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn isolated() -> Self {
        Self::isolated_with_wake(Arc::new(|| {}))
    }

    #[cfg(test)]
    pub(crate) fn isolated_with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { worker: Some(HistoryWorker::start_with(wake, Vec::new, Vec::new).unwrap()), ..Self::default() }
    }

    /// A store whose deletions edit the files `deletion_files` returns on the worker.
    #[cfg(test)]
    pub(crate) fn deleting_from(wake: Arc<dyn Fn() + Send + Sync>, deletion_files: impl Fn() -> Vec<PathBuf> + Send + 'static) -> Self {
        Self { worker: Some(HistoryWorker::start_with(wake, Vec::new, deletion_files).unwrap()), ..Self::default() }
    }

    /// A store that reads and edits `file` on the worker.
    #[cfg(test)]
    pub(crate) fn backed_by(wake: Arc<dyn Fn() + Send + Sync>, file: PathBuf) -> Self {
        let read = file.clone();
        Self { worker: Some(HistoryWorker::start_with(wake, move || vec![read.clone()], move || vec![file.clone()]).unwrap()), ..Self::default() }
    }

    /// Queue the result of a deletion, as the worker does.
    #[cfg(test)]
    pub(crate) fn report_deletion(&self, outcome: Option<DeletionNotice>) {
        self.worker.as_ref().unwrap().reply.send(HistoryResult::Delete(Ok(outcome))).unwrap();
    }

    /// Record a newly executed command from the active shell session.
    pub fn add_session_command(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        // Remove prior duplicate in session commands if present
        if let Some(pos) = self.session_commands.iter().position(|c| c == trimmed) {
            self.session_commands.remove(pos);
        }
        self.session_commands.push_front(trimmed.to_string());
        if self.session_commands.len() > 500 {
            self.session_commands.pop_back();
        }
        // Insert into items if not present or move to top in O(1) when new
        if let Some(pos) = self.items.iter().position(|c| c == trimmed) {
            if let Some(existing) = self.items.remove(pos) {
                self.items.push_front(existing);
            }
        } else {
            self.items.push_front(trimmed.to_string());
            if self.items.len() > MAX_HISTORY_ITEMS {
                self.items.pop_back();
            }
        }
    }

    /// Set the completion notifier without giving the terminal layer UI dependencies.
    pub fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<()> {
        self.worker = Some(HistoryWorker::start(wake)?);
        Ok(())
    }

    fn enqueue(&mut self, request: HistoryRequest) -> bool {
        if self.worker.is_none() {
            match HistoryWorker::start(Arc::new(|| {})) {
                Ok(worker) => self.worker = Some(worker),
                Err(_) => { self.error = Some("Unable to start the history worker."); return false; }
            }
        }
        let worker = self.worker.as_ref().unwrap();
        match worker.requests.try_send(HistoryOperation { request, results: worker.reply.clone(), wake: worker.wake.clone() }) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                self.error = Some("History is busy. Try again after pending work finishes.");
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.error = Some("The history worker is unavailable.");
                false
            }
        }
    }

    /// Preserve the selected entry unless its deletion was accepted by the worker.
    pub fn remove(&mut self, item_index: usize) -> Option<String> {
        let command = self.items.get(item_index)?.clone();
        if !self.enqueue(HistoryRequest::Delete(command.clone())) { return None; }
        self.pending_deletions += 1;
        self.revision = self.revision.wrapping_add(1);
        self.items.remove(item_index);
        self.session_commands.retain(|c| c != &command);
        Some(command)
    }

    /// Discovery, metadata and file reads all execute on the ordered worker.
    pub fn reload_if_changed(&mut self) {
        self.reload();
    }

    pub fn reload(&mut self) {
        let revision = self.revision.wrapping_add(1);
        if self.enqueue(HistoryRequest::Reload(revision)) { self.revision = revision; }
    }

    pub fn take_error(&mut self) -> Option<&'static str> { self.error.take() }

    pub fn take_notice(&mut self) -> Option<DeletionNotice> { self.notice.take() }

    /// Whether a deletion's outcome is still to come or was not taken yet.
    pub fn has_unreported_deletion(&self) -> bool {
        self.pending_deletions > 0 || self.error.is_some() || self.notice.is_some()
    }

    /// Give back a taken notice nobody saw, and wake the consumer to look again.
    pub fn return_notice(&mut self, notice: DeletionNotice) {
        self.notice = DeletionNotice::merge(self.notice, Some(notice));
        if let Some(worker) = &self.worker { (worker.wake)(); }
    }

    /// Apply only current snapshots, retaining commands recorded since the request.
    /// Returns the list one replaced, for what the consumer keeps by its index.
    pub fn poll(&mut self) -> Option<VecDeque<String>> {
        let mut replaced = None;
        while let Some(result) = self.worker.as_ref().and_then(|w| w.results.try_recv().ok()) {
            self.apply(result, &mut replaced);
        }
        replaced
    }

    /// Block until every deletion has its result, or until `deadline`. For a
    /// consumer about to end, which gets no more wake-ups.
    pub fn wait_for_deletions(&mut self, deadline: Instant) {
        let mut replaced = None;
        while self.pending_deletions > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(Ok(result)) = self.worker.as_ref().map(|w| w.results.recv_timeout(left)) else { return };
            self.apply(result, &mut replaced);
        }
    }

    fn apply(&mut self, result: HistoryResult, replaced: &mut Option<VecDeque<String>>) {
        if matches!(result, HistoryResult::Delete(_)) {
            self.pending_deletions = self.pending_deletions.saturating_sub(1);
        }
        match result {
            HistoryResult::Reload(revision, Ok(snapshot)) if revision == self.revision => {
                if snapshot.read_failed { self.error.get_or_insert("Some shell history files could not be read."); }
                let mut seen = HashSet::new();
                let items = self.session_commands.iter().cloned().chain(snapshot.items)
                    .filter(|c| seen.insert(c.clone())).take(MAX_HISTORY_ITEMS).collect();
                let old = std::mem::replace(&mut self.items, items);
                replaced.get_or_insert(old);
            }
            // A deletion error is more urgent than a reload error of the same poll.
            HistoryResult::Reload(_, Err(())) => { self.error.get_or_insert("Unable to read shell history."); }
            HistoryResult::Delete(Err(error)) => self.error = Some(error),
            HistoryResult::Delete(Ok(notice)) => self.notice = DeletionNotice::merge(self.notice, notice),
            HistoryResult::Reload(_, Ok(_)) => {}
        }
    }

    /// Items matching `query` under the FZF rules, ordered by `sort`. An empty
    /// query matches everything in history order.
    pub fn filter(&self, query: &str, sort: SortMode) -> Vec<MatchResult> {
        let q = query.trim();
        if q.is_empty() {
            return (0..self.items.len())
                .map(|i| MatchResult {
                    item_index: i,
                    score: 0,
                    match_indices: Vec::new(),
                })
                .collect();
        }

        let terms = parse_fzf_query(q);
        let prepared: Vec<PreparedTerm> = terms.iter().map(FzfTerm::prepare).collect();
        let mut matches = Vec::new();

        for (idx, cmd) in self.items.iter().enumerate() {
            if let Some(m) = match_prepared_terms(&prepared, cmd, idx) {
                matches.push(m);
            }
        }

        if sort == SortMode::Relevance {
            matches.sort_by_key(|m| -m.score);
        } else {
            // Recency: original history order (newest first)
            matches.sort_by_key(|m| m.item_index);
        }
        matches
    }
}

const HISTORY_QUEUE_CAPACITY: usize = 16;

enum HistoryRequest { Reload(u64), Delete(String) }
enum HistoryResult {
    Reload(u64, Result<HistorySnapshot, ()>),
    /// `Ok(None)`: the command is gone from every file Litty reads.
    /// `Err`: what to tell the user.
    Delete(Result<Option<DeletionNotice>, &'static str>),
}
#[derive(Clone)]
struct HistorySnapshot {
    items: VecDeque<String>,
    read_failed: bool,
}
struct HistoryCache {
    fingerprint: Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)>,
    snapshot: HistorySnapshot,
}
struct HistoryOperation {
    request: HistoryRequest,
    results: SyncSender<HistoryResult>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
struct HistoryWorker {
    requests: SyncSender<HistoryOperation>,
    results: Receiver<HistoryResult>,
    reply: SyncSender<HistoryResult>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl std::fmt::Debug for HistoryWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("HistoryWorker") }
}
impl HistoryWorker {
    fn start(wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        // All windows share one writer: independently renaming the same history
        // file can otherwise undo another window's accepted deletion.
        static REQUESTS: std::sync::OnceLock<std::io::Result<SyncSender<HistoryOperation>>> = std::sync::OnceLock::new();
        let requests = REQUESTS.get_or_init(|| Self::spawn_service(candidate_history_files, active_shell_history_files))
            .as_ref().map_err(|error| std::io::Error::new(error.kind(), "history worker unavailable"))?.clone();
        Ok(Self::client(requests, wake))
    }

    fn client(requests: SyncSender<HistoryOperation>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (reply, results) = mpsc::sync_channel(HISTORY_QUEUE_CAPACITY);
        Self { requests, results, reply, wake }
    }

    #[cfg(test)]
    fn start_with(wake: Arc<dyn Fn() + Send + Sync>, discover: impl Fn() -> Vec<PathBuf> + Send + 'static, deletion_files: impl Fn() -> Vec<PathBuf> + Send + 'static) -> std::io::Result<Self> {
        Ok(Self::client(Self::spawn_service(discover, move || DeletionFiles { edit: deletion_files(), ..Default::default() })?, wake))
    }

    fn spawn_service(
        discover: impl Fn() -> Vec<PathBuf> + Send + 'static,
        deletion_files: impl Fn() -> DeletionFiles + Send + 'static,
    ) -> std::io::Result<SyncSender<HistoryOperation>> {
        Self::spawn_service_using(discover, deletion_files, |work| std::thread::Builder::new().name("litty-history".into()).stack_size(128 * 1024).spawn(work).map(|_| ()))
    }

    fn spawn_service_using(
        discover: impl Fn() -> Vec<PathBuf> + Send + 'static,
        deletion_files: impl Fn() -> DeletionFiles + Send + 'static,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> std::io::Result<SyncSender<HistoryOperation>> {
        let (requests, rx) = mpsc::sync_channel::<HistoryOperation>(HISTORY_QUEUE_CAPACITY);
        spawn(Box::new(move || {
            let mut cache = None;
            while let Ok(operation) = rx.recv() {
                let result = match operation.request {
                    HistoryRequest::Reload(revision) => HistoryResult::Reload(revision, load_history(discover(), &mut cache).map_err(|_| ())),
                    HistoryRequest::Delete(command) => {
                        cache = None;
                        HistoryResult::Delete(delete_command(&command, deletion_files(), &discover))
                    }
                };
                if operation.results.send(result).is_ok() { (operation.wake)(); }
            }
        }))?;
        Ok(requests)
    }
}

fn load_history(files: Vec<PathBuf>, cache: &mut Option<HistoryCache>) -> std::io::Result<HistorySnapshot> {
    let mut fingerprint = Vec::with_capacity(files.len());
    let mut first_error = None;
    for file in files {
        let metadata = match std::fs::metadata(&file).and_then(|metadata| metadata.modified().map(|mtime| (mtime, metadata.len()))) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => { first_error.get_or_insert(error); continue; }
        };
        fingerprint.push((file, metadata));
    }
    if first_error.is_none()
        && let Some(previous) = cache.as_ref().filter(|previous| previous.fingerprint == fingerprint) {
            return Ok(previous.snapshot.clone());
        }
    let mut snapshot = HistorySnapshot { items: VecDeque::new(), read_failed: false };
    let mut seen = HashSet::new();
    for (file, metadata) in &fingerprint {
        if metadata.is_some() && snapshot.items.len() < MAX_HISTORY_ITEMS
            && let Err(error) = parse_history_file_dedup(file, &mut seen, &mut snapshot.items, MAX_HISTORY_ITEMS) {
                first_error.get_or_insert(error);
            }
    }
    if let Some(error) = first_error {
        // Optional unreadable files must not hide successfully loaded history.
        // Retry partial snapshots next time instead of caching them as clean.
        *cache = None;
        if snapshot.items.is_empty() { return Err(error); }
        snapshot.read_failed = true;
    } else {
        *cache = Some(HistoryCache { fingerprint, snapshot: snapshot.clone() });
    }
    Ok(snapshot)
}

/// Candidate history file locations ordered by priority.
fn candidate_history_files() -> Vec<PathBuf> {
    let mut files = Vec::new();

    // 1. $HISTFILE if set and non-empty
    if let Ok(histfile) = std::env::var("HISTFILE")
        && !histfile.trim().is_empty() {
            files.push(PathBuf::from(histfile));
        }

    let home = std::env::var("HOME").ok().map(PathBuf::from);
    let shell = crate::terminal::pty::running_shell().unwrap_or_default();

    if let Some(ref h) = home {
        // 2. Shell-specific primary history file
        if shell.ends_with("zsh") {
            files.push(h.join(".zsh_history"));
            files.push(h.join(".bash_history"));
        } else if shell.ends_with("fish") {
            files.push(h.join(".local/share/fish/fish_history"));
            files.push(h.join(".zsh_history"));
            files.push(h.join(".bash_history"));
        } else {
            files.push(h.join(".bash_history"));
            files.push(h.join(".zsh_history"));
        }

        // 3. XDG standard paths
        if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
            files.push(PathBuf::from(xdg_data).join("fish/fish_history"));
        } else {
            files.push(h.join(".local/share/fish/fish_history"));
        }
    }

    // Deduplicate candidate paths
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for f in files {
        if seen.insert(f.clone()) {
            unique.push(f);
        }
    }
    unique
}

/// One logical history entry: its exact on-disk byte range plus the decoded command.
#[derive(Debug)]
struct RawEntry {
    /// Byte range in the file, including the trailing newline(s).
    span: std::ops::Range<usize>,
    /// Decoded command, or `None` for blank lines and bash timestamp comments.
    command: Option<String>,
    /// Bash `HISTTIMEFORMAT` comment line (`#1729835432`) that belongs to the next entry.
    is_timestamp: bool,
}

fn is_fish_history(path: &Path) -> bool {
    path.to_string_lossy().contains("fish_history")
}

/// Zsh history files are "metafied": bytes `0x83..` are escaped as `0x83, byte ^ 0x20`.
fn is_zsh_history(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if name.contains("zsh") || name.contains("zhistory") {
        return true;
    }
    let shell_is_zsh = crate::terminal::pty::running_shell().is_some_and(|s| s.ends_with("zsh"));
    shell_is_zsh && std::env::var_os("HISTFILE").is_some_and(|h| Path::new(&h) == path)
}

/// Reverse zsh's `metafy()`: `0x83, b` decodes to `b ^ 0x20`.
fn unmetafy(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut it = bytes.iter();
    while let Some(&b) = it.next() {
        if b == 0x83
            && let Some(&next) = it.next() {
                out.push(next ^ 0x20);
                continue;
            }
        out.push(b);
    }
    out
}

fn decode_history_bytes(bytes: &[u8], zsh: bool) -> String {
    if zsh && bytes.contains(&0x83)
        && let Ok(s) = String::from_utf8(unmetafy(bytes)) {
            return s;
        }
    String::from_utf8_lossy(bytes).into_owned()
}

/// `line` without its last `\` when that joins it to the line below, which starts
/// `rest`. zsh marks every line of an entry but the last one like that and tells
/// it from a command that ends in `\` itself. Bash marks nothing: there the
/// command goes on only if the `\` is not escaped, and never into a timestamp.
fn strip_continuation<'a>(line: &'a [u8], rest: &[u8], zsh: bool) -> Option<&'a [u8]> {
    let stripped = line.strip_suffix(b"\\")?;
    if rest.is_empty() {
        return None;
    }
    if !zsh {
        let is_escaped = stripped.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1;
        let below = rest.split(|&b| b == b'\n').next().unwrap_or_default();
        if is_escaped || is_bash_timestamp(&String::from_utf8_lossy(below)) {
            return None;
        }
    }
    Some(stripped)
}

/// Split a bash / zsh history file into entries. A line that continues onto the
/// next one (see `strip_continuation`) is joined to it; the backslash is dropped.
fn split_line_entries(bytes: &[u8], zsh: bool) -> Vec<RawEntry> {
    let mut entries = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    let mut content: Vec<u8> = Vec::new();
    while pos < bytes.len() {
        let line_end = bytes[pos..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| pos + i);
        let next = (line_end + 1).min(bytes.len());
        let line = &bytes[pos..line_end];
        if !content.is_empty() {
            content.push(b'\n');
        }
        if let Some(stripped) = strip_continuation(line, &bytes[next..], zsh) {
            content.extend_from_slice(stripped);
            pos = next;
            continue;
        }
        content.extend_from_slice(line);
        entries.push(line_entry(start..next, &content, zsh));
        content.clear();
        start = next;
        pos = next;
    }
    entries
}

fn line_entry(span: std::ops::Range<usize>, content: &[u8], zsh: bool) -> RawEntry {
    let text = decode_history_bytes(content, zsh);
    let command = extract_line_command(&text).map(str::to_owned);
    RawEntry { span, command, is_timestamp: is_bash_timestamp(&text) }
}

/// Whether the untrimmed `line` is a comment that Bash writes above an entry when
/// `HISTTIMEFORMAT` is set. A shorter number is a comment the user typed. The line
/// of a file with CRLF line ends still has its `\r`.
fn is_bash_timestamp(line: &str) -> bool {
    /// Digits of the seconds since 1970, from 2001 to 2286.
    const MIN_DIGITS: usize = 10;
    let line = line.strip_suffix('\r').unwrap_or(line);
    line.strip_prefix('#').is_some_and(|time| time.len() >= MIN_DIGITS && time.bytes().all(|b| b.is_ascii_digit()))
}

/// The command of a line in zsh's extended format, `: <start>:<duration>;<command>`.
/// `: note; cmd` is a command of its own, not one with a timestamp.
fn strip_zsh_timestamp(line: &str) -> Option<&str> {
    let (times, command) = line.strip_prefix(": ")?.split_once(';')?;
    let (start, duration) = times.split_once(':')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    // The duration is negative when the clock was set back meanwhile.
    (is_number(start) && is_number(duration.strip_prefix('-').unwrap_or(duration))).then_some(command)
}

/// Reverse fish's history escaping in one pass: `\\` is a backslash and `\n`
/// a newline. Two `replace` calls would read the `\n` inside `\\n` first.
fn unescape_fish(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Split a fish history file into `- cmd: <command>` blocks (each block runs until
/// the next `- cmd:` line and includes its `when:` / `paths:` lines).
fn split_fish_entries(bytes: &[u8]) -> Vec<RawEntry> {
    let mut entries: Vec<RawEntry> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let line_end = bytes[pos..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| pos + i);
        let next = (line_end + 1).min(bytes.len());
        let line = String::from_utf8_lossy(&bytes[pos..line_end]);
        if let Some(rest) = line.trim().strip_prefix("- cmd:") {
            let cmd = unescape_fish(rest.trim());
            let command = (!cmd.is_empty()).then_some(cmd);
            entries.push(RawEntry { span: pos..next, command, is_timestamp: false });
        } else if let Some(last) = entries.last_mut() {
            last.span.end = next;
        } else {
            // Preamble before the first entry.
            entries.push(RawEntry { span: pos..next, command: None, is_timestamp: false });
        }
        pos = next;
    }
    entries
}

/// The first bytes of a ksh93 history file.
const KSH93_MAGIC: &[u8] = &[0x81, 0x01];

/// Split a ksh93 history file into its commands. Each ends with NUL and is padded
/// with another one to an even offset. In between are command numbers, six bytes
/// each: `0x82`, NUL, three bytes of any value, NUL.
/// Only for reading: what is between the commands belongs to no entry.
fn split_ksh93_entries(bytes: &[u8]) -> Vec<RawEntry> {
    const NUMBER_MARK: u8 = 0x82;
    const NUMBER_LEN: usize = 6;
    let mut entries = Vec::new();
    let mut pos = KSH93_MAGIC.len();
    while let Some(&first) = bytes.get(pos) {
        if first == 0 {
            pos += 1;
        } else if bytes[pos..].starts_with(&[NUMBER_MARK, 0]) {
            pos += NUMBER_LEN;
        } else {
            let end = bytes[pos..].iter().position(|&b| b == 0).map_or(bytes.len(), |i| pos + i);
            let text = String::from_utf8_lossy(&bytes[pos..end]);
            let command = text.trim();
            entries.push(RawEntry { span: pos..end, command: (!command.is_empty()).then(|| command.to_string()), is_timestamp: false });
            pos = end;
        }
    }
    entries
}

fn split_history_entries(path: &Path, bytes: &[u8]) -> Vec<RawEntry> {
    if bytes.starts_with(KSH93_MAGIC) {
        split_ksh93_entries(bytes)
    } else if is_fish_history(path) {
        split_fish_entries(bytes)
    } else {
        split_line_entries(bytes, is_zsh_history(path))
    }
}

fn decode_history_cow(bytes: &[u8], zsh: bool) -> std::borrow::Cow<'_, str> {
    if zsh && bytes.contains(&0x83)
        && let Ok(s) = String::from_utf8(unmetafy(bytes)) {
            return std::borrow::Cow::Owned(s);
        }
    String::from_utf8_lossy(bytes)
}

fn extract_line_command(text: &str) -> Option<&str> {
    if is_bash_timestamp(text) {
        return None;
    }
    let line = text.trim();
    let cmd = strip_zsh_timestamp(line).unwrap_or(line).trim();
    (!cmd.is_empty()).then_some(cmd)
}

/// Parse shell history file into `out`, deduplicating against `seen` *before* allocating
/// owned `String`s for duplicate lines.
fn parse_history_file_dedup(
    path: &Path,
    seen: &mut HashSet<Box<str>>,
    out: &mut VecDeque<String>,
    max_items: usize,
) -> std::io::Result<()> {
    let bytes = std::fs::read(path)?;
    if bytes.starts_with(KSH93_MAGIC) || is_fish_history(path) {
        for entry in split_history_entries(path, &bytes).into_iter().rev() {
            if let Some(cmd) = entry.command
                && !seen.contains(cmd.as_str()) {
                    seen.insert(cmd.as_str().into());
                    out.push_back(cmd);
                    if out.len() >= max_items {
                        break;
                    }
                }
        }
        return Ok(());
    }

    let zsh = is_zsh_history(path);
    // Collect logical line byte ranges (or joined multi-line ranges) in forward order,
    // then iterate in reverse (newest first) and only allocate String when not in `seen`.
    enum LineSlice<'a> {
        Borrowed(&'a [u8]),
        Joined(Vec<u8>),
    }
    impl<'a> LineSlice<'a> {
        #[inline]
        fn as_bytes(&self) -> &[u8] {
            match self {
                LineSlice::Borrowed(b) => b,
                LineSlice::Joined(v) => v.as_slice(),
            }
        }
    }

    let mut raw_lines: Vec<LineSlice<'_>> = Vec::new();
    let mut pos = 0;
    let mut content: Vec<u8> = Vec::new();
    while pos < bytes.len() {
        let line_end = bytes[pos..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |i| pos + i);
        let next = (line_end + 1).min(bytes.len());
        let line = &bytes[pos..line_end];
        if !content.is_empty() {
            content.push(b'\n');
        }
        if let Some(stripped) = strip_continuation(line, &bytes[next..], zsh) {
            content.extend_from_slice(stripped);
            pos = next;
            continue;
        }
        if content.is_empty() {
            raw_lines.push(LineSlice::Borrowed(line));
        } else {
            content.extend_from_slice(line);
            raw_lines.push(LineSlice::Joined(std::mem::take(&mut content)));
        }
        pos = next;
    }

    for raw in raw_lines.into_iter().rev() {
        let decoded = decode_history_cow(raw.as_bytes(), zsh);
        if let Some(cmd) = extract_line_command(&decoded)
            && !seen.contains(cmd) {
                let s = cmd.to_string();
                seen.insert(s.as_str().into());
                out.push_back(s);
                if out.len() >= max_items {
                    break;
                }
            }
    }
    Ok(())
}

/// Parse shell history file into commands (appends in reverse-chronological order).
#[cfg(test)]
fn parse_history_file(path: &Path, out: &mut Vec<String>) {
    let Ok(bytes) = std::fs::read(path) else { return };
    // File bottom has the most recent commands.
    out.extend(split_history_entries(path, &bytes).into_iter().rev().filter_map(|e| e.command));
}

/// Why Litty does not delete from a history file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotEditable {
    /// See `is_binary_ksh_history`.
    BinaryKsh,
    /// See `may_hold_another_command`.
    UnclearEntry,
}

impl std::fmt::Display for NotEditable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BinaryKsh => "binary ksh history",
            Self::UnclearEntry => "a line of a longer entry",
        })
    }
}

impl std::error::Error for NotEditable {}

impl From<NotEditable> for std::io::Error {
    fn from(reason: NotEditable) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, reason)
    }
}

/// `entries` cut above each Bash timestamp. What is above the first one has none,
/// and there each line is an entry. Below one, the lines up to the next can be one
/// entry. Known limit: a comment of ten or more digits inside an entry of several
/// lines still splits it.
fn split_at_timestamps(entries: &[RawEntry]) -> impl Iterator<Item = &[RawEntry]> {
    entries.chunk_by(|_, below| !below.is_timestamp)
}

/// Whether deleting `cmd`, a line of `group`, with everything below the timestamp
/// that `group` starts with could take something else along. Bash writes a command
/// of several lines, or several commands that are one entry, as they are, and only
/// the timestamp above marks where the entry starts. The same lines can be
/// commands of their own, added while `HISTTIMEFORMAT` was not set: the file does
/// not say which, so they are never taken apart.
fn may_hold_another_command(group: &[RawEntry], cmd: &str) -> bool {
    let lines = || group.iter().filter_map(|entry| entry.command.as_deref());
    lines().any(|line| line != cmd) || (lines().nth(1).is_some() && may_be_part_of_a_command(cmd))
}

/// `line` with everything quoted or escaped replaced by `"`, so that `'done'`
/// is no keyword. `None` if a quote or a bracket stays open, or a `}` closes
/// none. Quotes and brackets nest: the first `"` in `"$(echo "a")"` ends inside.
fn mask_quoted(line: &str) -> Option<String> {
    /// Marks an open `$'...'` string, which has escapes, unlike `'...'`.
    const ANSI_QUOTE: char = '$';
    /// Marks an open `(` that is not part of `$(`.
    const SUBSHELL: char = '(';
    let mut masked = String::with_capacity(line.len());
    // What closes each open quote and bracket, or its mark above.
    let mut open: Vec<char> = Vec::new();
    let mut previous = ' ';
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        let within = open.last().copied();
        let mut kept = '"';
        match (within, c) {
            (Some('\''), '\'') | (Some(ANSI_QUOTE), '\'') | (Some('"'), '"') | (Some('`'), '`') => {
                open.pop();
            }
            (Some('\''), _) => {}
            (_, '\\') => {
                chars.next()?;
            }
            (Some(ANSI_QUOTE), _) => {}
            (_, '`') => open.push('`'),
            // Within `"`, only `$(` and `${` start something.
            (Some('"'), '(' | '{') if previous != '$' => {}
            (_, '(' | '{') => {
                open.push(match c {
                    '{' => '}',
                    _ if previous == '$' => ')',
                    _ => SUBSHELL,
                });
                kept = c;
            }
            (Some('"'), _) => {}
            (_, '"') => open.push('"'),
            (_, '\'') => open.push(if previous == '$' { ANSI_QUOTE } else { '\'' }),
            (_, ')') => {
                // One that closes nothing ends a pattern of `case`, or is text.
                if matches!(within, Some(')' | SUBSHELL)) {
                    open.pop();
                }
                masked.push(c);
                // What follows a `$(...)` is an argument, not a new command.
                kept = if within == Some(')') { '"' } else { ' ' };
            }
            (_, '}') => {
                open.pop().filter(|&close| close == '}')?;
                kept = c;
            }
            _ => kept = c,
        }
        previous = if c == '\\' { '"' } else { c };
        masked.push(kept);
    }
    open.is_empty().then_some(masked)
}

/// The keywords in `masked` (see `mask_quoted`) that stand where a command starts.
fn keywords(masked: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for command in masked.split([';', '&', '|', '(', ')', '\n']) {
        // These can have an option or a name before the command.
        let mut anywhere = false;
        for word in command.split_whitespace() {
            match word {
                "if" | "fi" | "case" | "esac" | "for" | "while" | "until" | "select" | "do" | "done" | "{" | "}" => found.push(word),
                "then" | "elif" | "else" | "!" => {}
                "time" | "coproc" | "function" => {
                    found.push(word);
                    anywhere = true;
                }
                _ if anywhere => {}
                _ => break,
            }
        }
    }
    found
}

/// Whether `line` leaves something open or closes what it did not open: a quote,
/// a bracket, a compound command, a here-document or an operator. When it is hard
/// to tell the answer is yes.
fn may_be_part_of_a_command(line: &str) -> bool {
    let Some(masked) = mask_quoted(line) else { return true };
    let keywords = keywords(&masked);
    let count = |name: &str| keywords.iter().filter(|&&word| word == name).count();
    let tests = |bracket: &str| masked.split([';', '&', '|', '(', ')', ' ', '\t', '\n']).filter(|&word| word == bracket).count();
    let loops: usize = ["for", "while", "until", "select"].into_iter().map(count).sum();
    let end = masked.trim_end();
    count("if") != count("fi")
        || count("case") != count("esac")
        || loops != count("do")
        || loops != count("done")
        || count("{") != count("}")
        || tests("[[") != tests("]]")
        || (count("case") == 0 && masked.contains(";;"))
        || (!masked.contains('{') && (end.ends_with("()") || count("function") > 0))
        || masked.replace("<<<", "").contains("<<")
        || ["|", "|&", "&&"].iter().any(|operator| end.ends_with(operator))
}

/// Whether the history file at `path` with these `bytes` has an entry `cmd`.
fn has_command(path: &Path, bytes: &[u8], cmd: &str) -> bool {
    split_history_entries(path, bytes).iter().any(|entry| entry.command.as_deref() == Some(cmd))
}

/// Return `bytes` with every entry equal to `cmd` removed (each along with a bash
/// timestamp comment directly preceding it), or `None` if nothing matched.
/// The popup lists a command once, so deleting it must leave no copy behind: when
/// one of them may be a line of a longer Bash entry, none is removed.
/// All other entries are kept byte-for-byte, so metafied zsh data is never re-encoded.
fn strip_command_entries(path: &Path, bytes: &[u8], cmd: &str) -> Result<Option<Vec<u8>>, NotEditable> {
    let entries = split_history_entries(path, bytes);
    // zsh marks the lines of an entry, and fish escapes them.
    let is_marked = is_zsh_history(path) || is_fish_history(path);
    let is_cmd = |entry: &RawEntry| entry.command.as_deref() == Some(cmd);
    let mut kept: Vec<&RawEntry> = Vec::with_capacity(entries.len());
    let mut removed = false;
    for group in split_at_timestamps(&entries) {
        if !is_marked && group.first().is_some_and(|entry| entry.is_timestamp) {
            if !group.iter().any(is_cmd) {
                kept.extend(group);
            } else if may_hold_another_command(group, cmd) {
                return Err(NotEditable::UnclearEntry);
            } else {
                // Its blank lines go too: Bash would add them to the entry above.
                removed = true;
            }
            continue;
        }
        for entry in group {
            if is_cmd(entry) {
                if kept.last().is_some_and(|e| e.is_timestamp) {
                    kept.pop();
                }
                removed = true;
                continue;
            }
            kept.push(entry);
        }
    }
    if !removed {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(bytes.len());
    for entry in kept {
        out.extend_from_slice(&bytes[entry.span.clone()]);
    }
    Ok(Some(out))
}

/// The files the running shell keeps its history in.
#[derive(Debug, Default)]
struct DeletionFiles {
    /// The ones a deletion rewrites.
    edit: Vec<PathBuf>,
    /// Links to the file of another shell: only read.
    linked: Vec<PathBuf>,
    /// Why it is not known whose one more file is. Its path is not kept: the
    /// deletion fails, also if the file can be read by then.
    unknown: Option<std::io::Error>,
}

/// Remove `cmd` from the files to edit, then look for it in the linked ones and
/// the other `discover`ed ones, which are only read. One of the latter that is
/// missing or unreadable does not count as holding the command. The error is the
/// text to show.
fn delete_command(cmd: &str, files: DeletionFiles, discover: impl Fn() -> Vec<PathBuf>) -> Result<Option<DeletionNotice>, &'static str> {
    let mut removed = false;
    delete_and_look(cmd, files, discover, &mut removed).map_err(|error| {
        if removed { PARTLY_DELETED } else { deletion_error_text(&error) }
    })
}

/// `delete_command`; `removed` is set once the command has left a file, also when
/// another one fails after that.
fn delete_and_look(cmd: &str, files: DeletionFiles, discover: impl Fn() -> Vec<PathBuf>, removed: &mut bool) -> std::io::Result<Option<DeletionNotice>> {
    for path in &files.edit {
        *removed |= remove_command_from_file(path, cmd)?;
    }
    let mut still_linked = false;
    for path in &files.linked {
        still_linked |= has_command(path, &std::fs::read(path)?, cmd);
    }
    if let Some(error) = files.unknown {
        return Err(error);
    }
    let still_elsewhere = discover().iter().filter(|path| !files.edit.contains(path))
        .any(|path| std::fs::read(path).is_ok_and(|bytes| has_command(path, &bytes, cmd)));
    Ok(if still_linked {
        Some(DeletionNotice::LinkedElsewhere)
    } else if still_elsewhere {
        Some(DeletionNotice::StillElsewhere)
    } else if *removed {
        None
    } else {
        Some(DeletionNotice::NotFound)
    })
}

/// The error of a deletion that failed after the command left one file.
const PARTLY_DELETED: &str = "Deleted from one history file. Another one could not be read or changed and may still have the command.";

const UNCLEAR_ENTRY: &str = "Nothing was deleted: this line may be part of a longer command in the history file. Edit the file to remove it.";

/// Never names the command: it may be a password.
fn deletion_error_text(error: &std::io::Error) -> &'static str {
    match error.get_ref().and_then(|reason| reason.downcast_ref()) {
        Some(NotEditable::BinaryKsh) => "Nothing was deleted: the history file is in ksh's binary format, which Litty cannot edit.",
        Some(NotEditable::UnclearEntry) => UNCLEAR_ENTRY,
        None => "Unable to save the history deletion. Reopen history to refresh.",
    }
}

/// The first bytes of the history files of ksh93 and mksh. Both are binary:
/// ksh93 ends commands with NUL and pads them to even offsets, mksh numbers
/// them. A line inside one can be part of a longer command, so removing lines
/// would damage other entries.
fn is_binary_ksh_history(bytes: &[u8]) -> bool {
    bytes.starts_with(KSH93_MAGIC) || bytes.starts_with(&[0xAB, 0xCD])
}

/// Remove `cmd` from one history file: write the result to a private temp file in
/// the same directory and atomically `rename` it over the original. If the shell
/// appends to the file meanwhile, start over from the newer content; fail if that
/// keeps happening. `Ok(false)`: the file does not hold `cmd`. The error of a file
/// that must not be changed holds a `NotEditable`.
fn remove_command_from_file(path: &Path, cmd: &str) -> std::io::Result<bool> {
    remove_command_from_file_using(path, cmd, || {})
}

/// `before_check` runs before each check for a concurrent write.
fn remove_command_from_file_using(path: &Path, cmd: &str, mut before_check: impl FnMut()) -> std::io::Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;

    // Rewrite the real file, not a symlink pointing at it (e.g. dotfiles repos).
    // The format is still detected from the configured path (`HISTFILE`, `.zsh_history`).
    let format_path = path;
    let path = std::fs::canonicalize(path)?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(".{file_name}.litty-{}-{count}-{nanos}.tmp", std::process::id()));
    /// Removes the temp file on every exit; after the rename there is nothing left to remove.
    struct TempCleanup<'a>(&'a Path);
    impl Drop for TempCleanup<'_> {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0);
        }
    }

    for _ in 0..3 {
        let before = std::fs::metadata(&path)?;
        let original = std::fs::read(&path)?;
        if is_binary_ksh_history(&original) {
            return Err(NotEditable::BinaryKsh.into());
        }
        let Some(updated) = strip_command_entries(format_path, &original, cmd)? else {
            return Ok(false);
        };

        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        let _cleanup = TempCleanup(&tmp);
        file.write_all(&updated)
            .and_then(|_| file.sync_all())
            .and_then(|_| std::fs::set_permissions(&tmp, before.permissions()))?;
        drop(file);

        before_check();
        let after = std::fs::metadata(&path)?;
        if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
            continue;
        }
        std::fs::rename(&tmp, &path)?;
        return Ok(true);
    }
    Err(std::io::Error::other("the history file kept changing"))
}

/// Whether `shell` keeps its history in `path` when `$HISTFILE` names it. The
/// variable can be inherited from another shell, so the shell must be one that
/// uses it, and neither the path nor the file it leads to may name only others.
fn is_own_histfile(shell: &str, path: &Path, home: &Path) -> std::io::Result<bool> {
    // ksh93 and mksh write only a binary file, which the deletion then refuses
    // and reports. A text file is another shell's, whatever its name.
    let writes_binary = Path::new(shell).file_name().is_some_and(|name| name == "ksh93" || name == "mksh");
    Ok(match histfile_name_of(shell, path, home) {
        Some(shell) => (!writes_binary || has_binary_ksh_history(path)?) && leads_to_file_of(shell, path, home)?,
        None => false,
    })
}

/// The name `is_named_for` knows `shell` by, if `shell` uses `$HISTFILE` and
/// `path` as written does not name only others.
fn histfile_name_of(shell: &str, path: &Path, home: &Path) -> Option<&'static str> {
    let shell = match Path::new(shell).file_name().and_then(std::ffi::OsStr::to_str) {
        Some("zsh") => "zsh",
        Some("bash" | "rbash") => "bash",
        Some("sh") => "sh",
        Some("ksh" | "ksh93" | "mksh") => "ksh",
        _ => return None,
    };
    is_named_for(shell, path, home).then_some(shell)
}

/// Whether a deletion from `path` would edit a file of `shell`: it rewrites the
/// one a symlink leads to, which can be another shell's whatever the link is called.
fn leads_to_file_of(shell: &str, path: &Path, home: &Path) -> std::io::Result<bool> {
    let real = std::fs::canonicalize(path)?;
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_owned());
    Ok(is_named_for(shell, &real, &home))
}

/// Whether `path` names `shell` or no shell at all. The file name and its
/// directory say it; when they name none, the nearest directory above that does
/// decides: `~/.zsh/cache/history` is zsh's. `home` and what is above it do not
/// count, a user can be called `fish`.
fn is_named_for(shell: &str, path: &Path, home: &Path) -> bool {
    let text = |name: Option<&std::ffi::OsStr>| name.unwrap_or_default().to_string_lossy().into_owned();
    let path = path.strip_prefix(home).unwrap_or(path);
    let file = text(path.file_name());
    let dir = text(path.parent().and_then(Path::file_name));
    // Whole words only: a home directory can be called `bashir` or `fisher`.
    let dir_names = |dir: &str, name: &str| dir.split(|c: char| !c.is_alphanumeric()).any(|word| word == name);
    const SHELLS: [&str; 4] = ["zsh", "bash", "ksh", "fish"];
    let mut named: Vec<&str> = SHELLS.into_iter()
        .filter(|&name| file.contains(name) || dir_names(&dir, name) || (name == "zsh" && file.contains("zhistory")))
        .collect();
    // The default name of ksh, and the one POSIX gives for `sh`. Compared whole:
    // `.bash_history` and `.zsh_history` contain `sh_history`.
    if file == ".sh_history" {
        named.extend(["sh", "ksh"]);
    }
    if named.is_empty() {
        named = path.ancestors().skip(2)
            .map(|above| text(above.file_name()))
            .map(|dir| SHELLS.into_iter().filter(|name| dir_names(&dir, name)).collect::<Vec<_>>())
            .find(|named| !named.is_empty()).unwrap_or_default();
    }
    named.is_empty() || named.contains(&shell)
}

/// `is_binary_ksh_history` for a file.
fn has_binary_ksh_history(path: &Path) -> std::io::Result<bool> {
    let mut magic = Vec::with_capacity(2);
    std::fs::File::open(path)?.take(2).read_to_end(&mut magic)?;
    Ok(is_binary_ksh_history(&magic))
}

/// Whether there is a file at `path`, or an error other than its absence hides
/// it: that one must be reported, not taken for "no history yet".
fn may_exist(path: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    std::fs::metadata(path).map_or_else(|error| !matches!(error.kind(), NotFound | NotADirectory), |_| true)
}

/// The history files of the running shell: an existing `$HISTFILE` that is its
/// own (`is_own_histfile`), else the default ones it writes. Those that are links
/// to another shell's file are not edited. Empty when it has none yet or is one
/// Litty does not know (e.g. nushell): another shell's file is never a substitute.
fn active_shell_history_files() -> DeletionFiles {
    let shell = crate::terminal::pty::running_shell().unwrap_or_default();
    let var = |name| std::env::var(name).ok();
    history_files_of(&shell, var("HISTFILE"), var("HOME").map(PathBuf::from), var("XDG_DATA_HOME"))
}

/// `active_shell_history_files` for `shell` and the variables it depends on.
fn history_files_of(shell: &str, histfile: Option<String>, home: Option<PathBuf>, xdg_data: Option<String>) -> DeletionFiles {
    if let Some(histfile) = histfile {
        let blank = histfile.trim().is_empty();
        let p = PathBuf::from(histfile);
        if !blank && may_exist(&p) {
            match is_own_histfile(shell, &p, home.as_deref().unwrap_or(Path::new(""))) {
                Ok(true) => return DeletionFiles { edit: vec![p], ..Default::default() },
                Ok(false) => {}
                Err(error) => return DeletionFiles { unknown: Some(error), ..Default::default() },
            }
        }
    }
    let mut files = DeletionFiles::default();
    let Some(h) = home else { return files; };
    let mut add = |shell: &str, p: PathBuf| {
        if may_exist(&p) {
            let list = match leads_to_file_of(shell, &p, &h) {
                Ok(true) => &mut files.edit,
                Ok(false) => &mut files.linked,
                Err(error) => { files.unknown = Some(error); return; }
            };
            if !list.contains(&p) { list.push(p); }
        }
    };
    if shell.ends_with("zsh") {
        add("zsh", h.join(".zsh_history"));
    } else if shell.ends_with("fish") {
        add("fish", h.join(".local/share/fish/fish_history"));
        if let Some(xdg) = xdg_data {
            add("fish", PathBuf::from(xdg).join("fish/fish_history"));
        }
    } else if shell.ends_with("bash") {
        add("bash", h.join(".bash_history"));
    }
    files
}

/// Parse an FZF query string into individual match terms.
///
/// Supports:
/// - `'pattern` or `"pattern"`: exact substring match
/// - `^pattern`: prefix match
/// - `pattern$`: suffix match
/// - `!pattern`: inverse match (must not contain)
/// - `!^pattern`: inverse prefix
/// - `!pattern$`: inverse suffix
/// - `pattern`: fuzzy subsequence match
pub fn parse_fzf_query(query: &str) -> Vec<FzfTerm> {
    let mut terms = Vec::new();
    for raw in query.split_whitespace() {
        if raw.is_empty() {
            continue;
        }
        if let Some(rest) = raw.strip_prefix('!') {
            if rest.starts_with('\'') || rest.starts_with('"') {
                let pat = rest[1..].trim_end_matches('"');
                if !pat.is_empty() {
                    terms.push(FzfTerm::Inverse(pat.to_string()));
                }
            } else if let Some(pat) = rest.strip_prefix('^') {
                if !pat.is_empty() {
                    terms.push(FzfTerm::InversePrefix(pat.to_string()));
                }
            } else if rest.ends_with('$') && rest.len() > 1 {
                let pat = &rest[..rest.len() - 1];
                if !pat.is_empty() {
                    terms.push(FzfTerm::InverseSuffix(pat.to_string()));
                }
            } else if !rest.is_empty() {
                terms.push(FzfTerm::Inverse(rest.to_string()));
            }
        } else if raw.starts_with('\'') || (raw.starts_with('"') && raw.ends_with('"') && raw.len() > 1) {
            let pat = raw.trim_matches('\'').trim_matches('"');
            if !pat.is_empty() {
                terms.push(FzfTerm::Exact(pat.to_string()));
            }
        } else if let Some(pat) = raw.strip_prefix('^') {
            if !pat.is_empty() {
                terms.push(FzfTerm::Prefix(pat.to_string()));
            }
        } else if raw.ends_with('$') && raw.len() > 1 {
            let pat = &raw[..raw.len() - 1];
            if !pat.is_empty() {
                terms.push(FzfTerm::Suffix(pat.to_string()));
            }
        } else {
            terms.push(FzfTerm::Fuzzy(raw.to_string()));
        }
    }
    terms
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKind {
    Exact,
    Prefix,
    Suffix,
    Inverse,
    InversePrefix,
    InverseSuffix,
    Fuzzy,
}

#[derive(Debug, Clone)]
pub struct PreparedTerm {
    pub kind: TermKind,
    pub pattern: String,
    pub pattern_lower: String,
    pub pattern_chars: Vec<char>,
    pub pattern_bytes: Vec<u8>,
    pub pattern_bytes_lower: Vec<u8>,
    pub is_smart_case: bool,
    pub is_ascii: bool,
}

impl FzfTerm {
    pub fn prepare(&self) -> PreparedTerm {
        let (kind, p) = match self {
            FzfTerm::Exact(s) => (TermKind::Exact, s),
            FzfTerm::Prefix(s) => (TermKind::Prefix, s),
            FzfTerm::Suffix(s) => (TermKind::Suffix, s),
            FzfTerm::Inverse(s) => (TermKind::Inverse, s),
            FzfTerm::InversePrefix(s) => (TermKind::InversePrefix, s),
            FzfTerm::InverseSuffix(s) => (TermKind::InverseSuffix, s),
            FzfTerm::Fuzzy(s) => (TermKind::Fuzzy, s),
        };
        let is_smart_case = p.chars().any(|c| c.is_uppercase());
        let pattern_lower = p.to_lowercase();
        let pattern_chars: Vec<char> = if is_smart_case {
            p.chars().collect()
        } else {
            pattern_lower.chars().collect()
        };
        let is_ascii = p.is_ascii();
        let pattern_bytes = p.as_bytes().to_vec();
        let pattern_bytes_lower = pattern_lower.as_bytes().to_vec();

        PreparedTerm {
            kind,
            pattern: p.clone(),
            pattern_lower,
            pattern_chars,
            pattern_bytes,
            pattern_bytes_lower,
            is_smart_case,
            is_ascii,
        }
    }
}

/// Match command text against pre-compiled FZF terms with smart-case and scoring.
pub fn match_prepared_terms(terms: &[PreparedTerm], text: &str, recency_rank: usize) -> Option<MatchResult> {
    if terms.is_empty() {
        return Some(MatchResult {
            item_index: recency_rank,
            score: 0,
            match_indices: Vec::new(),
        });
    }

    let is_text_ascii = text.is_ascii();
    let all_terms_ascii = terms.iter().all(|t| t.is_ascii);

    if is_text_ascii && all_terms_ascii {
        match_ascii_terms(terms, text, recency_rank)
    } else {
        match_unicode_terms(terms, text, recency_rank)
    }
}

/// Fast-path zero-allocation matcher for ASCII shell commands and search queries.
fn match_ascii_terms(terms: &[PreparedTerm], text: &str, recency_rank: usize) -> Option<MatchResult> {
    let t_bytes = text.as_bytes();
    let t_len = t_bytes.len();

    let mut scratch = [0u8; 256];
    let lower_storage: Vec<u8>;
    let t_lower: &[u8] = if t_len <= scratch.len() {
        for (dst, &b) in scratch.iter_mut().zip(t_bytes) {
            *dst = b.to_ascii_lowercase();
        }
        &scratch[..t_len]
    } else {
        lower_storage = t_bytes.iter().map(|&b| b.to_ascii_lowercase()).collect();
        &lower_storage
    };

    let mut total_score = 0i32;
    let mut all_match_indices = Vec::new();

    for term in terms {
        let p_pat = if term.is_smart_case {
            &term.pattern_bytes
        } else {
            &term.pattern_bytes_lower
        };
        let target = if term.is_smart_case { t_bytes } else { t_lower };
        let p_len = p_pat.len();

        match term.kind {
            TermKind::Inverse => {
                if target.windows(p_len).any(|w| w == p_pat.as_slice()) {
                    return None;
                }
            }
            TermKind::InversePrefix => {
                if target.starts_with(p_pat) {
                    return None;
                }
            }
            TermKind::InverseSuffix => {
                if target.ends_with(p_pat) {
                    return None;
                }
            }
            TermKind::Prefix => {
                if target.starts_with(p_pat) {
                    all_match_indices.extend(0..p_len);
                    total_score += 3000;
                } else {
                    return None;
                }
            }
            TermKind::Suffix => {
                if target.ends_with(p_pat) {
                    let start = t_len.saturating_sub(p_len);
                    all_match_indices.extend(start..t_len);
                    total_score += 2500;
                } else {
                    return None;
                }
            }
            TermKind::Exact => {
                let byte_pos = target.windows(p_len).position(|w| w == p_pat.as_slice())?;
                all_match_indices.extend(byte_pos..byte_pos + p_len);
                total_score += 2000 - (byte_pos as i32 * 3);
                if byte_pos == 0 {
                    total_score += 500;
                } else {
                    let prev = t_bytes[byte_pos - 1];
                    if prev == b' ' || prev == b'-' || prev == b'_' || prev == b'/' || prev == b'.' {
                        total_score += 300;
                    }
                }
            }
            TermKind::Fuzzy => {
                if let Some(byte_pos) = target.windows(p_len).position(|w| w == p_pat.as_slice()) {
                    all_match_indices.extend(byte_pos..byte_pos + p_len);
                    total_score += 1500 - (byte_pos as i32 * 2);
                    if byte_pos == 0 {
                        total_score += 400;
                    } else {
                        let prev = t_bytes[byte_pos - 1];
                        if prev == b' ' || prev == b'-' || prev == b'_' || prev == b'/' || prev == b'.' {
                            total_score += 250;
                        }
                    }
                } else {
                    let mut p_idx = 0;
                    let mut last_match: Option<usize> = None;
                    let mut term_score = 600;
                    let start_len = all_match_indices.len();

                    for (t_idx, &b) in target.iter().enumerate() {
                        if p_idx < p_len && b == p_pat[p_idx] {
                            all_match_indices.push(t_idx);
                            if let Some(last) = last_match
                                && last + 1 == t_idx {
                                    term_score += 50;
                                }
                            if t_idx == 0 {
                                term_score += 100;
                            } else {
                                let prev = t_bytes[t_idx - 1];
                                if prev == b' ' || prev == b'-' || prev == b'_' || prev == b'/' || prev == b'.' {
                                    term_score += 80;
                                }
                            }
                            last_match = Some(t_idx);
                            p_idx += 1;
                        }
                    }
                    if p_idx == p_len {
                        total_score += term_score;
                    } else {
                        all_match_indices.truncate(start_len);
                        return None;
                    }
                }
            }
        }
    }

    all_match_indices.sort_unstable();
    all_match_indices.dedup();

    total_score -= (recency_rank as i32).min(500);

    Some(MatchResult {
        item_index: recency_rank,
        score: total_score,
        match_indices: all_match_indices,
    })
}

/// Maps each char index of the lowercased text back to the char index of the
/// original text it came from. `None` when lowercasing kept every char count
/// (the maps are then identical). A char such as U+0130 lowercases to several
/// chars, which would otherwise shift every later position.
fn lower_to_original_map(text: &str, lower_len: usize, orig_len: usize) -> Option<Vec<usize>> {
    if lower_len == orig_len {
        return None;
    }
    let mut map = Vec::with_capacity(lower_len);
    for (orig_idx, c) in text.chars().enumerate() {
        map.extend(std::iter::repeat_n(orig_idx, c.to_lowercase().count()));
    }
    debug_assert_eq!(map.len(), lower_len);
    Some(map)
}

/// Appends the original-text char indices covered by the half-open range
/// `start..end` of the search target (translated through `map` when the
/// target is the lowercased text).
fn extend_original_range(out: &mut Vec<usize>, map: Option<&[usize]>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    match map {
        Some(m) => out.extend(m[start]..=m[end - 1]),
        None => out.extend(start..end),
    }
}

/// Unicode fallback matcher for multilingual commands and search queries.
fn match_unicode_terms(terms: &[PreparedTerm], text: &str, recency_rank: usize) -> Option<MatchResult> {
    let t_str_lower = text.to_lowercase();
    let t_lower: Vec<char> = t_str_lower.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();
    let lower_map = lower_to_original_map(text, t_lower.len(), t_chars.len());

    let mut total_score = 0i32;
    let mut all_match_indices = Vec::new();

    for term in terms {
        let is_smart_case = term.is_smart_case;
        let p_pat = if is_smart_case { &term.pattern } else { &term.pattern_lower };
        let target = if is_smart_case { text } else { &t_str_lower };
        let p_chars = &term.pattern_chars;
        // Chars of `target`, and the map from their indices to original-text ones.
        let (target_chars, idx_map): (&[char], Option<&[usize]>) =
            if is_smart_case { (&t_chars, None) } else { (&t_lower, lower_map.as_deref()) };

        match term.kind {
            TermKind::Inverse => {
                if target.contains(p_pat.as_str()) {
                    return None;
                }
            }
            TermKind::InversePrefix => {
                if target.starts_with(p_pat.as_str()) {
                    return None;
                }
            }
            TermKind::InverseSuffix => {
                if target.ends_with(p_pat.as_str()) {
                    return None;
                }
            }
            TermKind::Prefix => {
                if target.starts_with(p_pat.as_str()) {
                    extend_original_range(&mut all_match_indices, idx_map, 0, p_chars.len());
                    total_score += 3000;
                } else {
                    return None;
                }
            }
            TermKind::Suffix => {
                if target.ends_with(p_pat.as_str()) {
                    let end = target_chars.len();
                    let start = end.saturating_sub(p_chars.len());
                    extend_original_range(&mut all_match_indices, idx_map, start, end);
                    total_score += 2500;
                } else {
                    return None;
                }
            }
            TermKind::Exact => {
                let byte_pos = target.find(p_pat.as_str())?;
                let char_pos = target[..byte_pos].chars().count();
                extend_original_range(&mut all_match_indices, idx_map, char_pos, char_pos + p_chars.len());
                total_score += 2000 - (char_pos as i32 * 3);
                if char_pos == 0 {
                    total_score += 500;
                } else {
                    let prev = target_chars[char_pos - 1];
                    if prev == ' ' || prev == '-' || prev == '_' || prev == '/' || prev == '.' {
                        total_score += 300;
                    }
                }
            }
            TermKind::Fuzzy => {
                if let Some(byte_pos) = target.find(p_pat.as_str()) {
                    let char_pos = target[..byte_pos].chars().count();
                    extend_original_range(&mut all_match_indices, idx_map, char_pos, char_pos + p_chars.len());
                    total_score += 1500 - (char_pos as i32 * 2);
                    if char_pos == 0 {
                        total_score += 400;
                    } else {
                        let prev = target_chars[char_pos - 1];
                        if prev == ' ' || prev == '-' || prev == '_' || prev == '/' || prev == '.' {
                            total_score += 250;
                        }
                    }
                } else {
                    let mut p_idx = 0;
                    let mut last_match: Option<usize> = None;
                    let mut term_score = 600;
                    let start_len = all_match_indices.len();

                    for (t_idx, &tch) in target_chars.iter().enumerate() {
                        if p_idx < p_chars.len() && tch == p_chars[p_idx] {
                            extend_original_range(&mut all_match_indices, idx_map, t_idx, t_idx + 1);
                            if let Some(last) = last_match
                                && last + 1 == t_idx {
                                    term_score += 50;
                                }
                            if t_idx == 0 {
                                term_score += 100;
                            } else {
                                let prev = target_chars[t_idx - 1];
                                if prev == ' ' || prev == '-' || prev == '_' || prev == '/' || prev == '.' {
                                    term_score += 80;
                                }
                            }
                            last_match = Some(t_idx);
                            p_idx += 1;
                        }
                    }
                    if p_idx == p_chars.len() {
                        total_score += term_score;
                    } else {
                        all_match_indices.truncate(start_len);
                        return None;
                    }
                }
            }
        }
    }

    all_match_indices.sort_unstable();
    all_match_indices.dedup();

    total_score -= (recency_rank as i32).min(500);

    Some(MatchResult {
        item_index: recency_rank,
        score: total_score,
        match_indices: all_match_indices,
    })
}

/// Match command text against parsed FZF terms with smart-case and scoring.
#[allow(dead_code)]
pub fn match_fzf_terms(terms: &[FzfTerm], text: &str, recency_rank: usize) -> Option<MatchResult> {
    if terms.is_empty() {
        return Some(MatchResult {
            item_index: recency_rank,
            score: 0,
            match_indices: Vec::new(),
        });
    }
    let prepared: Vec<PreparedTerm> = terms.iter().map(FzfTerm::prepare).collect();
    match_prepared_terms(&prepared, text, recency_rank)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_does_not_perform_filesystem_work_on_the_caller() {
        let mut store = HistoryStore::new();
        store.reload_if_changed();
        assert!(store.items.is_empty(), "reload must enqueue work instead of discovering/statting history on the UI thread");
    }

    #[test]
    fn blocked_discovery_never_blocks_ui_work_and_completion_wakes_the_consumer() {
        let path = temp_history(".bash_history", b"disk command\n");
        let read_path = path.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::start_with(Arc::new(move || { let _ = wake_tx.send(()); }), move || {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            vec![read_path.clone()]
        }, Vec::new).unwrap());
        store.reload_if_changed();
        entered_rx.recv().unwrap();
        store.add_session_command("UI remains responsive");
        assert_eq!(store.items[0], "UI remains responsive");
        release_tx.send(()).unwrap();
        wake_rx.recv().unwrap();
        assert!(store.poll().is_some());
        assert_eq!(store.items, ["UI remains responsive", "disk command"]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn closing_a_client_with_a_full_reply_queue_does_not_strand_the_service() {
        let requests = HistoryWorker::spawn_service(Vec::new, DeletionFiles::default).unwrap();
        let first = HistoryWorker::client(requests.clone(), Arc::new(|| {}));
        for revision in 0..=HISTORY_QUEUE_CAPACITY {
            requests.send(HistoryOperation { request: HistoryRequest::Reload(revision as u64), results: first.reply.clone(), wake: first.wake.clone() }).unwrap();
        }
        drop(first);
        let second = HistoryWorker::client(requests.clone(), Arc::new(|| {}));
        requests.send(HistoryOperation { request: HistoryRequest::Reload(99), results: second.reply.clone(), wake: second.wake.clone() }).unwrap();
        assert!(matches!(second.results.recv_timeout(std::time::Duration::from_secs(3)).unwrap(), HistoryResult::Reload(99, Ok(_))));
    }

    #[test]
    fn ordered_worker_keeps_both_deletions_and_discovers_off_the_caller() {
        let path = temp_history(".bash_history", b"first\nsecond\nkeep\n");
        let read_path = path.clone();
        let delete_path = path.clone();
        let caller = std::thread::current().id();
        let (wake_tx, wake_rx) = mpsc::channel();
        let requests = HistoryWorker::spawn_service(move || {
            assert_ne!(std::thread::current().id(), caller);
            vec![read_path.clone()]
        }, move || DeletionFiles { edit: vec![delete_path.clone()], ..Default::default() }).unwrap();
        let mut first = HistoryStore::new();
        let mut second = HistoryStore::new();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || { let _ = wake_tx.send(()); });
        first.worker = Some(HistoryWorker::client(requests.clone(), notify.clone()));
        second.worker = Some(HistoryWorker::client(requests, notify));
        first.items = VecDeque::from(["first".into(), "second".into(), "keep".into()]);
        second.items = first.items.clone();
        first.reload(); // This snapshot must not resurrect the next deletion.
        assert_eq!(first.remove(0).as_deref(), Some("first"));
        assert_eq!(second.remove(1).as_deref(), Some("second"));
        first.reload();
        first.add_session_command("new session");
        for _ in 0..4 { wake_rx.recv().unwrap(); }
        assert!(first.poll().is_some());
        second.poll();
        assert_eq!(first.items, ["new session", "keep"]);
        assert_eq!(std::fs::read(&path).unwrap(), b"keep\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn history_worker_spawn_failure_is_reported_without_filesystem_work() {
        let result = HistoryWorker::spawn_service_using(|| panic!("discovery must not run"), || panic!("deletion must not run"), |_| Err(std::io::Error::other("injected spawn failure")));
        assert!(matches!(result, Err(error) if error.to_string() == "injected spawn failure"));
    }

    #[test]
    fn rejected_deletion_preserves_the_entry_and_reports_full_or_disconnected() {
        let (requests, receiver) = mpsc::sync_channel(HISTORY_QUEUE_CAPACITY);
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::client(requests, Arc::new(|| {})));
        store.add_session_command("preserved");
        for _ in 0..HISTORY_QUEUE_CAPACITY { store.reload(); }
        assert_eq!(store.remove(0), None);
        assert_eq!(store.items[0], "preserved");
        assert_eq!(store.session_commands[0], "preserved");
        assert!(store.take_error().unwrap().contains("busy"));
        drop(receiver);
        assert_eq!(store.remove(0), None);
        assert!(store.take_error().unwrap().contains("unavailable"));
        assert_eq!(store.items[0], "preserved");
    }

    #[test]
    fn stale_snapshot_cannot_resurrect_an_accepted_deletion() {
        let (requests, _receiver) = mpsc::sync_channel(HISTORY_QUEUE_CAPACITY);
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::client(requests, Arc::new(|| {})));
        store.add_session_command("deleted");
        store.reload();
        let revision = store.revision;
        store.worker.as_ref().unwrap().reply.send(HistoryResult::Reload(revision, Ok(HistorySnapshot { items: VecDeque::from(["deleted".into()]), read_failed: false }))).unwrap();
        assert_eq!(store.remove(0).as_deref(), Some("deleted"));
        assert!(store.poll().is_none());
        assert!(store.items.is_empty());
    }

    #[test]
    fn unreadable_optional_history_preserves_readable_candidates_and_reports_partial_failure() {
        let path = temp_history(".zsh_history", b"readable command\n");
        let paths = vec![path.parent().unwrap().to_owned(), path.clone()];
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::start_with(Arc::new(move || { let _ = wake_tx.send(()); }), move || paths.clone(), Vec::new).unwrap());
        store.reload();
        wake_rx.recv().unwrap();
        store.poll();
        assert_eq!(store.items, ["readable command"], "an unreadable optional candidate must not hide valid history");
        assert!(store.take_error().unwrap().contains("read"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn worker_io_errors_complete_and_notify_without_logging_commands() {
        let path = temp_history(".bash_history", b"private command\n");
        let invalid = path.parent().unwrap().to_owned(); // Reading a directory fails on both supported OSes.
        let invalid_delete = invalid.clone();
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::start_with(Arc::new(move || { let _ = wake_tx.send(()); }), move || vec![invalid.clone()], move || vec![invalid_delete.clone()]).unwrap());
        store.add_session_command("private command");
        store.reload();
        wake_rx.recv().unwrap();
        assert!(store.poll().is_none());
        assert_eq!(store.take_error(), Some("Unable to read shell history."));
        store.remove(0).unwrap();
        wake_rx.recv().unwrap();
        store.poll();
        let error = store.take_error().unwrap();
        assert!(error.contains("Unable to save"));
        assert!(!error.contains("private command"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// What a deletion reported and left in the files.
    struct Deleted {
        error: Option<&'static str>,
        notice: Option<DeletionNotice>,
        zsh: Vec<u8>,
        bash: Vec<u8>,
    }

    /// Delete `command` through a worker that lists `.zsh_history` (the deletion
    /// target) and `.bash_history`.
    fn delete_with_zsh_active(zsh: &[u8], bash: &[u8], command: &str) -> Deleted {
        let zsh_path = temp_history(".zsh_history", zsh);
        let bash_path = zsh_path.with_file_name(".bash_history");
        std::fs::write(&bash_path, bash).unwrap();
        // Neither a missing nor an unreadable (directory) candidate says anything about the entry.
        let candidates = vec![zsh_path.clone(), zsh_path.with_file_name("missing"), zsh_path.parent().unwrap().to_owned(), bash_path.clone()];
        let target = zsh_path.clone();
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::start_with(Arc::new(move || { let _ = wake_tx.send(()); }), move || candidates.clone(), move || vec![target.clone()]).unwrap());
        store.add_session_command(command);
        assert_eq!(store.remove(0).as_deref(), Some(command));
        wake_rx.recv().unwrap();
        store.poll();
        assert!(store.items.is_empty(), "the entry leaves the list whatever the outcome");
        let deleted = Deleted { error: store.take_error(), notice: store.take_notice(), zsh: std::fs::read(&zsh_path).unwrap(), bash: std::fs::read(&bash_path).unwrap() };
        std::fs::remove_dir_all(zsh_path.parent().unwrap()).unwrap();
        deleted
    }

    #[test]
    fn deleting_an_entry_the_shell_has_not_written_yet_is_not_reported_as_success() {
        let deleted = delete_with_zsh_active(b": 1:0;ls\n", b"pwd\n", "echo unwritten");
        assert_eq!(deleted.error, None, "nothing failed");
        assert_eq!(deleted.notice, Some(DeletionNotice::NotFound), "no file held the command, so nothing was removed");
        assert_eq!((deleted.zsh.as_slice(), deleted.bash.as_slice()), (&b": 1:0;ls\n"[..], &b"pwd\n"[..]));
    }

    #[test]
    fn deleting_another_shells_entry_reports_that_it_stays() {
        let deleted = delete_with_zsh_active(b": 1:0;ls\n", b"#1798172541\necho other shell\n", "echo other shell");
        assert_eq!(deleted.error, None, "nothing failed");
        assert_eq!(deleted.notice, Some(DeletionNotice::StillElsewhere), "the entry is still on disk");
        assert_eq!(deleted.bash, b"#1798172541\necho other shell\n", "another shell's file is never changed");
        assert_eq!(deleted.zsh, b": 1:0;ls\n");
    }

    #[test]
    fn deleting_an_entry_of_both_shells_removes_one_and_reports_the_other() {
        let deleted = delete_with_zsh_active(b": 1:0;ls\n: 2:0;echo both\n", b"echo both\npwd\n", "echo both");
        assert_eq!(deleted.error, None, "nothing failed");
        assert_eq!(deleted.notice, Some(DeletionNotice::StillElsewhere), "the entry comes back at the next reload");
        assert_eq!(deleted.zsh, b": 1:0;ls\n");
        assert_eq!(deleted.bash, b"echo both\npwd\n", "another shell's file is never changed");
    }

    #[test]
    fn deleting_an_entry_of_the_active_shell_reports_no_error() {
        // The other file holds a longer command: only whole entries count.
        let deleted = delete_with_zsh_active(b": 1:0;ls\n: 2:0;echo gone\n", b"echo gone too\n", "echo gone");
        assert_eq!((deleted.error, deleted.notice), (None, None));
        assert_eq!(deleted.zsh, b": 1:0;ls\n");
        assert_eq!(deleted.bash, b"echo gone too\n");
    }

    #[test]
    fn deletion_texts_say_only_what_litty_knows() {
        assert_eq!(DeletionNotice::StillElsewhere.text(), "Another history file still has deleted commands");
        assert_eq!(DeletionNotice::NotFound.text(), "Not found in the files Litty reads; your shell may save it");
        assert_eq!(DeletionNotice::LinkedElsewhere.text(), "Still in your history file: it links to another shell's");
        assert_eq!(DeletionNotice::Both.text(), "Some deleted commands are still in a file or may be saved");
    }

    #[test]
    fn deletion_outcomes_merge_without_hiding_one() {
        use DeletionNotice::{Both, LinkedElsewhere, NotFound, StillElsewhere};
        let cases = [
            ([Some(LinkedElsewhere), Some(NotFound)], Some(Both)),
            ([Some(StillElsewhere), Some(LinkedElsewhere)], Some(Both)),
            ([None, Some(LinkedElsewhere)], Some(LinkedElsewhere)),
            ([Some(StillElsewhere), Some(NotFound)], Some(Both)),
            ([Some(NotFound), Some(StillElsewhere)], Some(Both)),
            ([Some(StillElsewhere), Some(StillElsewhere)], Some(StillElsewhere)),
            ([Some(NotFound), Some(NotFound)], Some(NotFound)),
            ([Some(Both), Some(NotFound)], Some(Both)),
            ([Some(StillElsewhere), Some(Both)], Some(Both)),
            ([Some(Both), None], Some(Both)),
            ([None, Some(NotFound)], Some(NotFound)),
            ([Some(StillElsewhere), None], Some(StillElsewhere)),
            ([Some(NotFound), None], Some(NotFound)),
            ([None, None], None),
        ];
        for (outcomes, expected) in cases {
            let mut store = HistoryStore::isolated();
            outcomes.into_iter().for_each(|outcome| store.report_deletion(outcome));
            store.poll();
            assert_eq!(store.take_notice(), expected, "one poll: {outcomes:?}");
            // The first one was taken but not seen, and comes back after the second.
            store.report_deletion(outcomes[1]);
            store.poll();
            if let Some(unseen) = outcomes[0] { store.return_notice(unseen); }
            assert_eq!(store.take_notice(), expected, "handed back: {outcomes:?}");
        }
    }

    #[test]
    fn a_reload_error_does_not_replace_a_deletion_error() {
        let unread = HistorySnapshot { items: VecDeque::new(), read_failed: true };
        for (reload, reload_error) in [(Err(()), "Unable to read shell history."), (Ok(unread), "Some shell history files could not be read.")] {
            for deletion_first in [true, false] {
                let mut store = HistoryStore::isolated();
                let reply = store.worker.as_ref().unwrap().reply.clone();
                let mut results = vec![HistoryResult::Delete(Err(deletion_error_text(&std::io::ErrorKind::PermissionDenied.into()))), HistoryResult::Reload(store.revision, reload.clone())];
                if !deletion_first { results.reverse(); }
                results.into_iter().for_each(|result| reply.send(result).unwrap());
                store.poll();
                assert!(store.take_error().unwrap().contains("save the history deletion"), "{reload_error} deletion first: {deletion_first}");
                reply.send(HistoryResult::Reload(store.revision, reload.clone())).unwrap();
                store.poll();
                assert_eq!(store.take_error(), Some(reload_error), "alone, a reload error is reported");
            }
        }
    }

    fn append(path: &Path, line: &[u8]) {
        std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(line).unwrap();
    }

    #[test]
    fn deleting_from_a_file_that_keeps_changing_is_an_error() {
        let path = temp_history(".bash_history", b"echo gone\n");
        let result = remove_command_from_file_using(&path, "echo gone", || append(&path, b"new\n"));
        assert!(result.is_err(), "the command is still in the file: {result:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"echo gone\nnew\nnew\nnew\n", "the other writer's lines survive");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp file stays behind");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn deleting_from_a_file_that_disappears_leaves_no_temp_file() {
        let path = temp_history(".bash_history", b"echo gone\necho kept\n");
        let result = remove_command_from_file_using(&path, "echo gone", || std::fs::remove_file(&path).unwrap());
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert!(left.is_empty(), "no temp file stays behind: {left:?}");
    }

    #[test]
    fn deleting_retries_after_a_concurrent_append() {
        let path = temp_history(".bash_history", b"echo gone\n");
        let mut appends = 1..=1;
        let result = remove_command_from_file_using(&path, "echo gone", || if appends.next().is_some() { append(&path, b"new\n") });
        assert!(result.unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn parse_fzf_query_tokens() {
        let terms = parse_fzf_query("^git 'status !commit feat$");
        assert_eq!(
            terms,
            vec![
                FzfTerm::Prefix("git".into()),
                FzfTerm::Exact("status".into()),
                FzfTerm::Inverse("commit".into()),
                FzfTerm::Suffix("feat".into()),
            ]
        );
    }

    #[test]
    fn fzf_prefix_and_suffix_match() {
        let terms = parse_fzf_query("^git main$");
        let res = match_fzf_terms(&terms, "git push origin main", 0).expect("should match prefix & suffix");
        assert!(res.match_indices.contains(&0));
        assert!(res.match_indices.contains(&19));
    }

    #[test]
    fn fzf_inverse_match() {
        let terms = parse_fzf_query("git !commit");
        assert!(match_fzf_terms(&terms, "git status", 0).is_some());
        assert!(match_fzf_terms(&terms, "git commit -m initial", 0).is_none());
    }

    #[test]
    fn fzf_exact_match() {
        let terms = parse_fzf_query("'test");
        let res = match_fzf_terms(&terms, "cargo test --all", 0).expect("should match exact");
        assert_eq!(res.match_indices, vec![6, 7, 8, 9]);
    }

    #[test]
    fn fzf_subsequence_fuzzy_match() {
        let terms = parse_fzf_query("gcm");
        let res = match_fzf_terms(&terms, "git commit -m initial", 0).expect("should match subsequence");
        assert_eq!(res.match_indices, vec![0, 4, 6]);
    }

    #[test]
    fn fzf_smart_case_matching() {
        let terms_lower = parse_fzf_query("litty");
        assert!(match_fzf_terms(&terms_lower, "Litty Terminal", 0).is_some());

        let terms_upper = parse_fzf_query("Litty");
        assert!(match_fzf_terms(&terms_upper, "Litty Terminal", 0).is_some());
        assert!(match_fzf_terms(&terms_upper, "litty terminal", 0).is_none());
    }

    #[test]
    fn session_command_recording() {
        let mut store = HistoryStore {
            items: VecDeque::from(["older 1".into(), "older 2".into()]),
            ..HistoryStore::default()
        };
        store.add_session_command("just_now_command");
        assert_eq!(store.items[0], "just_now_command");
        assert_eq!(store.session_commands[0], "just_now_command");
    }

    #[test]
    fn filter_orders_by_relevance_or_recency_and_matches_everything_when_empty() {
        let store = HistoryStore {
            items: VecDeque::from(["git status".into(), "ls -la".into(), "git stash".into()]),
            ..HistoryStore::default()
        };
        let all = store.filter("  ", SortMode::Relevance);
        assert_eq!(all.iter().map(|m| m.item_index).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(all.iter().all(|m| m.match_indices.is_empty()));
        let recent = store.filter("gt", SortMode::Recency);
        assert_eq!(recent.iter().map(|m| m.item_index).collect::<Vec<_>>(), [0, 2]);
        assert!(store.filter("zzz", SortMode::Relevance).is_empty());
    }

    #[test]
    fn parse_zsh_history_format() {
        let content = b": 1729835400:0;echo first\n: 1729835405:0;git commit -m \\\n  \"multiline commit\"\n: 1729835410:0;ls -la\n";
        let temp = temp_history(".zsh_history", content);
        let mut out = Vec::new();
        parse_history_file(&temp, &mut out);
        let _ = std::fs::remove_dir_all(temp.parent().unwrap());

        assert_eq!(out.len(), 3);
        assert_eq!(out[0], "ls -la");
        assert_eq!(out[1], "git commit -m \n  \"multiline commit\"");
        assert_eq!(out[2], "echo first");
    }

    #[test]
    fn parse_bash_history_format() {
        let content = b"#1729835400\ncargo check\n#1729835405\ngit status\n";
        let temp = temp_history(".bash_history", content);
        let mut out = Vec::new();
        parse_history_file(&temp, &mut out);
        let _ = std::fs::remove_dir_all(temp.parent().unwrap());

        assert_eq!(out.len(), 2);
        assert_eq!(out[0], "git status");
        assert_eq!(out[1], "cargo check");
    }

    fn temp_history(name: &str, content: &[u8]) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("litty_hist_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write temp hist");
        path
    }

    #[test]
    fn zsh_metafied_entries_decode_and_survive_removal() {
        // "ăn" = C4 83 6E, stored metafied by zsh as C4 83 A3 6E.
        let content = b": 1:0;echo \xC4\x83\xA3n\n: 2:0;git status\n: 3:0;ls\n";
        let path = temp_history(".zsh_history", content);

        let mut out = Vec::new();
        parse_history_file(&path, &mut out);
        assert_eq!(out, vec!["ls", "git status", "echo ăn"]);

        assert!(remove_command_from_file(&path, "git status").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b": 1:0;echo \xC4\x83\xA3n\n: 3:0;ls\n");

        assert!(remove_command_from_file(&path, "echo ăn").expect("remove unicode"));
        assert_eq!(std::fs::read(&path).unwrap(), b": 3:0;ls\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn removal_drops_whole_multiline_entry() {
        let content = b": 1:0;git commit -m \\\n  \"multi\"\n: 2:0;ls\n";
        let path = temp_history(".zsh_history", content);
        assert!(remove_command_from_file(&path, "git commit -m \n  \"multi\"").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b": 2:0;ls\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn only_a_zsh_timestamp_is_cut_off_a_command_that_starts_with_a_colon() {
        // The first two files as written by zsh 5.9 with and without
        // `extended_history`, the last one as written by Bash.
        for (name, content, commands, kept) in [
            (
                ".zsh_history",
                &b": 1798172552:0;: something; cmd\n: 1798172552:12;echo a\\\nb; cmd\n: 1798172553:0;cmd\n"[..],
                &["cmd", "echo a\nb; cmd", ": something; cmd"][..],
                &b": 1798172552:0;: something; cmd\n: 1798172552:12;echo a\\\nb; cmd\n"[..],
            ),
            (".zsh_history", b"\\: something; cmd\ncmd\n", &["cmd", "\\: something; cmd"], b"\\: something; cmd\n"),
            (
                ".bash_history",
                b": something; cmd\n: 5; cmd\n: 1:x;cmd\n: 1:;cmd\n: :1;cmd\ncmd\n",
                &["cmd", ": :1;cmd", ": 1:;cmd", ": 1:x;cmd", ": 5; cmd", ": something; cmd"],
                b": something; cmd\n: 5; cmd\n: 1:x;cmd\n: 1:;cmd\n: :1;cmd\n",
            ),
        ] {
            let path = temp_history(name, content);
            let mut out = Vec::new();
            parse_history_file(&path, &mut out);
            assert_eq!(out, commands);
            let (mut seen, mut listed) = (HashSet::new(), VecDeque::new());
            parse_history_file_dedup(&path, &mut seen, &mut listed, 100).unwrap();
            assert_eq!(listed, commands, "the popup lists what a deletion looks for");
            assert!(remove_command_from_file(&path, "cmd").unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), kept);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    /// As written by Bash with `HISTTIMEFORMAT` and `lithist` set.
    const BASH_MULTILINE: &[u8] = b"#1798172551\ndone\n#1798172552\nfor i in 1 2; do\necho $i\ndone\n#1798172553\necho \"a\nb\"\n#1798172554\necho last\n";

    #[test]
    fn a_line_of_a_multiline_bash_entry_is_not_cut_out() {
        // `done` is also an entry of its own, which stays too.
        for cmd in ["for i in 1 2; do", "echo $i", "done", "echo \"a", "b\""] {
            let path = temp_history(".bash_history", BASH_MULTILINE);
            let result = delete_command(cmd, DeletionFiles { edit: vec![path.clone()], ..DeletionFiles::default() }, Vec::new);
            assert_eq!(std::fs::read(&path).unwrap(), BASH_MULTILINE, "{cmd}");
            assert_eq!(result, Err(UNCLEAR_ENTRY), "{cmd}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_line_of_a_bash_entry_with_nested_quotes_is_not_cut_out() {
        // As written by Bash 3.2.
        let content = b"#1798172541\nx=\"$(echo \"p\nq\")\"\n#1798172542\ngit commit -m \"$(printf \"subject\nbody\")\"\n#1798172543\nls\n";
        for cmd in ["x=\"$(echo \"p", "q\")\"", "git commit -m \"$(printf \"subject", "body\")\""] {
            let path = temp_history(".bash_history", content);
            assert!(remove_command_from_file(&path, cmd).is_err(), "{cmd}");
            assert_eq!(std::fs::read(&path).unwrap(), content, "{cmd}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_command_of_a_bash_entry_with_several_is_not_cut_out() {
        // As written by Bash 3.2 for one entry of three commands (`history -s`),
        // also with a blank line or a comment that looks like a timestamp in it.
        // `echo b` is also an entry of its own, which stays too.
        for entries in [
            "#1798277961\necho b\n#1798277961\necho a\necho b\necho c\n",
            "#1798277980\necho b\n#1798277981\necho a\n\necho b\n",
            "#1798277988\necho b\n#1798277988\necho a\n#5\necho b\n",
            "#1798278060\necho b\n#1798278060\necho \"a\n#5\necho b\n#6\n\"\n",
        ] {
            let content = format!("{entries}#1798278061\necho last\n");
            let path = temp_history(".bash_history", content.as_bytes());
            let result = delete_command("echo b", DeletionFiles { edit: vec![path.clone()], ..DeletionFiles::default() }, Vec::new);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
            assert_eq!(result, Err(UNCLEAR_ENTRY));
            assert!(remove_command_from_file(&path, "echo last").unwrap(), "the entry below is not affected");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), entries);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_bash_entry_is_deleted_with_its_blank_lines_and_copies() {
        // The first and the last one as written by Bash 3.2. A blank line left behind
        // would join the entry above.
        for entry in ["echo a\n\n", "\necho a\n", "echo a\necho a\n"] {
            let path = temp_history(".bash_history", format!("#1798277972\necho b\n#1798277973\n{entry}#1798277974\necho last\n").as_bytes());
            assert!(remove_command_from_file(&path, "echo a").unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "#1798277972\necho b\n#1798277974\necho last\n", "{entry:?}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_comment_of_a_few_digits_is_a_command_and_not_a_timestamp() {
        // The Bash files are as Bash 3.2 writes them without `HISTTIMEFORMAT`.
        for (name, content, cmd, kept) in [
            (".bash_history", "echo one\n#1234\necho two\necho three\n", "echo three", "echo one\n#1234\necho two\n"),
            (".bash_history", "echo one\n#1234\necho two\n", "echo two", "echo one\n#1234\n"),
            (".bash_history", "echo one\n#1234\necho two\n", "#1234", "echo one\necho two\n"),
            (".zsh_history", "echo one\n#1234\necho two\n", "echo two", "echo one\n#1234\n"),
        ] {
            let path = temp_history(name, content.as_bytes());
            let (mut seen, mut listed) = (HashSet::new(), VecDeque::new());
            parse_history_file_dedup(&path, &mut seen, &mut listed, 100).unwrap();
            assert!(remove_command_from_file(&path, cmd).unwrap(), "{cmd}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);
            assert!(listed.iter().any(|line| line == "#1234"), "the popup lists it: {listed:?}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_bash_timestamp_can_end_in_a_carriage_return() {
        let content = "#1798277961\r\nfor i in 1; do\r\necho $i\r\ndone\r\n#1798277962\r\nls\r\n";
        let path = temp_history(".bash_history", content.as_bytes());
        let (mut seen, mut listed) = (HashSet::new(), VecDeque::new());
        parse_history_file_dedup(&path, &mut seen, &mut listed, 100).unwrap();
        let refused = remove_command_from_file(&path, "echo $i").is_err();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert!(refused);
        assert_eq!(listed, ["ls", "done", "echo $i", "for i in 1; do"], "no timestamp is listed");
        assert!(remove_command_from_file(&path, "ls").unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "#1798277961\r\nfor i in 1; do\r\necho $i\r\ndone\r\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn only_a_whole_line_is_a_bash_timestamp() {
        // The first line goes on in the blank one.
        let path = temp_history(".bash_history", b"#1798277972\\\n\necho a\necho b\n");
        assert!(remove_command_from_file(&path, "echo b").unwrap());
        assert!(remove_command_from_file(&path, "echo a").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"#1798277972\\\n\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_long_number_in_a_comment_does_not_hide_the_timestamps_below() {
        let path = temp_history(".bash_history", b"#12345678901234\necho a\n#1798277972\necho b\n#1798277973\necho c\n");
        assert!(remove_command_from_file(&path, "echo b").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"#12345678901234\necho a\n#1798277973\necho c\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_bash_command_that_ends_in_an_escaped_backslash_does_not_take_the_next_one_along() {
        // As written by Bash 3.2 with and without `HISTTIMEFORMAT`.
        for (content, kept) in [
            (&b"#1798278004\necho a \\\\\n#1798278005\necho last\n"[..], &b"#1798278005\necho last\n"[..]),
            (b"echo a \\\\\necho last\n", b"echo last\n"),
        ] {
            let path = temp_history(".bash_history", content);
            let mut out = Vec::new();
            parse_history_file(&path, &mut out);
            assert_eq!(out, ["echo last", "echo a \\\\"]);
            let (mut seen, mut listed) = (HashSet::new(), VecDeque::new());
            parse_history_file_dedup(&path, &mut seen, &mut listed, 100).unwrap();
            assert_eq!(listed, out, "the popup lists what a deletion looks for");
            assert!(remove_command_from_file(&path, "echo a \\\\").unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), kept);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_continued_line_of_a_bash_entry_is_deleted_with_the_rest() {
        // As written by Bash 3.2 for `history -s` of a command over two lines.
        let path = temp_history(".bash_history", b"#1798277996\necho a \\\necho b\n#1798277997\necho last\n");
        assert!(remove_command_from_file(&path, "echo a \necho b").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"#1798277997\necho last\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn harmless_words_do_not_block_the_commands_around_them() {
        for word in ["echo :)", "make do", "git log for me"] {
            let path = temp_history(".bash_history", format!("#1798172541\necho a\n#1798172542\n{word}\n{word}\n#1798172543\necho secret\n").as_bytes());
            assert!(remove_command_from_file(&path, "echo secret").unwrap());
            assert!(remove_command_from_file(&path, word).unwrap(), "{word}");
            assert_eq!(std::fs::read(&path).unwrap(), b"#1798172541\necho a\n");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
        // Below one timestamp these can be one entry.
        let content = b"#1798172541\necho :)\nmake do\ngit log for me\necho secret\n";
        let path = temp_history(".bash_history", content);
        assert!(remove_command_from_file(&path, "echo secret").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), content);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_entry_next_to_a_multiline_bash_entry_is_deleted_with_its_timestamp() {
        let path = temp_history(".bash_history", BASH_MULTILINE);
        assert!(remove_command_from_file(&path, "echo last").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), BASH_MULTILINE.strip_suffix(b"#1798172554\necho last\n").unwrap());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn bash_lines_without_a_timestamp_are_entries_of_their_own() {
        // Bash itself reads each line of such a file as one entry.
        let path = temp_history(".bash_history", b"for i in 1 2; do\necho $i\ndone\n#1798172541\nls\n");
        assert!(remove_command_from_file(&path, "echo $i").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"for i in 1 2; do\ndone\n#1798172541\nls\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn zsh_marks_the_lines_of_an_entry_so_none_is_unclear() {
        let content = b": 1:0;#1798172545\n: 2:0;for i in 1; do\\\necho $i\\\ndone\n: 3:0;echo $i\n: 4:0;ls (\n";
        let path = temp_history(".zsh_history", content);
        assert!(remove_command_from_file(&path, "echo $i").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b": 1:0;#1798172545\n: 2:0;for i in 1; do\\\necho $i\\\ndone\n: 4:0;ls (\n");
        assert!(remove_command_from_file(&path, "for i in 1; do\necho $i\ndone").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b": 1:0;#1798172545\n: 4:0;ls (\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_lone_comment_sign_is_not_a_bash_timestamp() {
        let path = temp_history(".bash_history", b"#\necho a\n#1798172541\nif x; then\n#\nfi\n");
        assert!(remove_command_from_file(&path, "echo a").unwrap());
        assert!(remove_command_from_file(&path, "fi").is_err(), "it belongs to the `if` above the comment");
        assert_eq!(std::fs::read(&path).unwrap(), b"#\n#1798172541\nif x; then\n#\nfi\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_line_that_is_part_of_a_longer_command_is_recognized() {
        for part in [
            "for i in 1 2; do", "for i in 1 2", "done", "while true", "if x; then", "fi", "case $x in", "a) echo;;", "esac",
            "f() {", "f()", "}", "function f", "(cd /", "echo $(ls", "cat <<EOF", "cat <<-'EOF'", "echo \"a", "echo 'a", "echo `ls",
            "a=(1", "ls |", "make &&", "make ||", "[[ -f a &&", "[[ -f a", "echo $'it\\'s", "echo a \\",
            "x=\"$(echo \"p", "echo \"$(ls", "echo \"`echo \"p", "echo \"${x:-\"p", "echo \"$(case x in a) echo \"p", "ls |&", "ls; if x",
            "a && while b", "f() if x", "! for i in 1", "time if x", "time -p if x", "f() { ls }", "while a; do echo $(ls) done", "coproc x while y", "{ if x", "if a; then if b; then c; fi",
        ] {
            assert!(may_be_part_of_a_command(part), "{part}");
        }
        for whole in [
            "ls", "echo \"a b\" 'c d'", "for i in 1 2; do echo $i; done", "if x; then y; else z; fi", "f() { ls; }", "echo $(ls) ${HOME}",
            "case x in (x) ls;; esac", "sleep 1 &", "a && b || c | d", "[[ -f a ]]", "cat <<< word", "echo it\\'s", "echo $'it\\'s'",
            "echo \"it's\"", "echo '\"'", "echo 'done'", "dofoo", "echo \"a\\\"b\"",
            "x=\"$(echo \"p q\")\"", "echo \"$(echo \"$(echo ')')\")\"", "echo \"`echo \"a\"`\"", "echo \"${x:-\"a b\"}\"",
            "echo :)", "make do", "git log for me", "echo if", "case x in a) ls;; esac", "if a; then if b; then c; fi fi",
            "(if x; then y; fi)", "echo $(for i in 1; do ls; done)", "for ((i=0;i<3;i++)); do ls; done", "while a; do { b; } done",
        ] {
            assert!(!may_be_part_of_a_command(whole), "{whole}");
        }
    }

    #[test]
    fn a_zsh_timestamp_with_a_negative_duration_belongs_to_its_command() {
        // zsh writes this when the clock was set back while the command ran.
        let path = temp_history(".zsh_history", b": 1798172552:-5;cmd\n: 1798172553:0;ls\n: 5:-;x\n: 5:--1;x\n");
        let mut out = Vec::new();
        parse_history_file(&path, &mut out);
        assert_eq!(out, [": 5:--1;x", ": 5:-;x", "ls", "cmd"]);
        assert!(remove_command_from_file(&path, "cmd").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b": 1798172553:0;ls\n: 5:-;x\n: 5:--1;x\n");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn removal_drops_bash_timestamp_and_keeps_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_history(".bash_history", b"#1798172500\ncargo check\n#1798172600\ngit status\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(remove_command_from_file(&path, "cargo check").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b"#1798172600\ngit status\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!remove_command_from_file(&path, "not there").expect("no-op"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn fish_escaped_backslash_before_n_stays_a_backslash() {
        // On disk: `printf 'a\\nb'` (escaped backslash, then `n`) and `echo x\ny` (a newline).
        let content = b"- cmd: printf 'a\\\\nb'\n  when: 1\n- cmd: echo x\\ny\n  when: 2\n";
        let path = temp_history("fish_history", content);
        let mut out = Vec::new();
        parse_history_file(&path, &mut out);
        assert_eq!(out, vec!["echo x\ny", "printf 'a\\nb'"]);
        assert!(remove_command_from_file(&path, "printf 'a\\nb'").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b"- cmd: echo x\\ny\n  when: 2\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn removal_drops_fish_block() {
        let content = b"- cmd: ls\n  when: 1\n- cmd: echo a\\nb\n  when: 2\n  paths:\n    - b\n";
        let path = temp_history("fish_history", content);
        let mut out = Vec::new();
        parse_history_file(&path, &mut out);
        assert_eq!(out, vec!["echo a\nb", "ls"]);
        assert!(remove_command_from_file(&path, "echo a\nb").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b"- cmd: ls\n  when: 1\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reload_if_changed_with_session_command() {
        let path = temp_history(".bash_history", b"disk command\n");
        let files = vec![path.clone()];
        let (wake_tx, wake_rx) = mpsc::sync_channel(1);
        let mut store = HistoryStore::new();
        store.worker = Some(HistoryWorker::start_with(Arc::new(move || { wake_tx.send(()).unwrap(); }), move || files.clone(), Vec::new).unwrap());
        store.reload_if_changed();
        store.add_session_command("prompt_command_before_open");
        wake_rx.recv().unwrap();
        assert!(store.poll().is_some());
        assert_eq!(store.items, ["prompt_command_before_open", "disk command"]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn add_session_command_caps_items() {
        let mut store = HistoryStore::new();
        for i in 0..(MAX_HISTORY_ITEMS + 50) {
            store.add_session_command(&format!("cmd_{i}"));
        }
        assert_eq!(store.items.len(), MAX_HISTORY_ITEMS);
        assert_eq!(store.items[0], format!("cmd_{}", MAX_HISTORY_ITEMS + 49));
    }

    #[test]
    fn removal_deletes_every_occurrence_with_its_timestamp() {
        let content = b"echo repeated\necho first\necho repeated\n#1798172541\necho repeated\n#1798172542\necho middle\n#1798172543\necho repeated\necho repeated\n";
        let path = temp_history(".bash_history", content);
        assert!(remove_command_from_file(&path, "echo repeated").expect("remove"));
        assert_eq!(std::fs::read(&path).unwrap(), b"echo first\n#1798172542\necho middle\n");
        assert!(!remove_command_from_file(&path, "echo repeated").expect("no-op"), "nothing left to remove");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The history file `shell` writes, by the shell's name; `None` for one
    /// whose history Litty does not know.
    fn history_file_of(home: &Path, shell: &str) -> Option<PathBuf> {
        match Path::new(shell).file_name().and_then(|n| n.to_str()) {
            Some("zsh") => Some(home.join(".zsh_history")),
            Some("fish") => Some(home.join(".local/share/fish/fish_history")),
            Some("bash") => Some(home.join(".bash_history")),
            _ => None,
        }
    }

    /// The shell a pane runs for an unusable `$SHELL`, as
    /// docs/guide/updates-and-cli.md (Shell) defines it.
    fn documented_fallback_shell() -> String {
        use crate::terminal::pty::{is_account_lock_shell, is_executable_file, passwd_shell, DEFAULT_SHELL};
        passwd_shell().filter(|p| !is_account_lock_shell(p) && is_executable_file(p))
            .or_else(|| is_executable_file(DEFAULT_SHELL).then(|| DEFAULT_SHELL.to_string()))
            .unwrap_or_else(|| "/bin/sh".into())
    }

    /// Child of `unusable_shell_env_reads_the_running_shells_history`:
    /// runs with an unusable `SHELL` and a temp `HOME`.
    #[test]
    #[ignore = "run in a child process by unusable_shell_env_reads_the_running_shells_history"]
    fn unusable_shell_env_child() {
        let Some(home) = std::env::var_os("LITTY_SHELL_READERS_HOME").map(PathBuf::from) else { return };
        let _pty = crate::terminal::pty::Pty::spawn_in(80, 24, 8, 16, None, None).expect("spawn the fallback shell");
        let running = documented_fallback_shell();
        // The AI context names this shell too (`app::ai_bridge`).
        assert_eq!(crate::terminal::pty::running_shell().as_deref(), Some(running.as_str()));
        assert_eq!(active_shell_history_files().edit, Vec::from_iter(history_file_of(&home, &running)), "running shell {running}");
        let histfile = home.join("custom_history");
        assert_eq!(is_zsh_history(&histfile), running.ends_with("zsh"), "HISTFILE format for running shell {running}");
        std::fs::write(home.with_extension("ran"), b"").unwrap();
    }

    #[test]
    fn unusable_shell_env_reads_the_running_shells_history() {
        let home = std::env::temp_dir().join(format!("litty_shell_readers_{}", std::process::id()));
        let fish = home.join(".local/share/fish/fish_history");
        std::fs::create_dir_all(fish.parent().unwrap()).unwrap();
        for file in [home.join(".zsh_history"), home.join(".bash_history"), fish] {
            std::fs::write(file, b"echo hi\n").unwrap();
        }
        // The bad SHELL must name another shell than the one that runs, or the
        // raw value would pick the right file too.
        let bad_shell = if documented_fallback_shell().ends_with("fish") { "/nonexistent/zsh" } else { "/nonexistent/fish" };
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "terminal::history::tests::unusable_shell_env_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env("LITTY_SHELL_READERS_HOME", &home)
            .env("SHELL", bad_shell)
            .env("HOME", &home)
            // Does not exist, so history import skips it; only its format is checked.
            .env("HISTFILE", home.join("custom_history"))
            .env_remove("XDG_DATA_HOME")
            .stdout(std::process::Stdio::null())
            .status().unwrap();
        let marker = home.with_extension("ran");
        let ran = marker.exists();
        let _ = std::fs::remove_file(marker);
        let _ = std::fs::remove_dir_all(&home);
        assert!(status.success(), "child failed: {status}");
        assert!(ran, "child test did not run (wrong --exact path?)");
    }

    /// Child of `a_shell_without_a_history_file_has_no_deletion_target` and, through
    /// `delete_in_child`, of the `HISTFILE` tests: deletes through the real worker,
    /// with the parent's `SHELL`, `HOME` and `HISTFILE`, and writes the error or notice
    /// (empty for none) to the marker. `LITTY_DELETION_TARGET` is the only file it may edit.
    #[test]
    #[ignore = "run in a child process by a_shell_without_a_history_file_has_no_deletion_target and the HISTFILE tests"]
    fn history_deletion_child() {
        let Some(marker) = std::env::var_os("LITTY_DELETION_MARKER") else { return };
        let (wake_tx, wake_rx) = mpsc::channel();
        let mut store = HistoryStore::new();
        store.set_wake(Arc::new(move || { let _ = wake_tx.send(()); })).unwrap();
        store.add_session_command("echo hi");
        assert_eq!(store.remove(0).as_deref(), Some("echo hi"));
        wake_rx.recv().unwrap();
        store.poll();
        let report = store.take_error().or(store.take_notice().map(DeletionNotice::text));
        assert_eq!(active_shell_history_files().edit, Vec::from_iter(std::env::var_os("LITTY_DELETION_TARGET").map(PathBuf::from)));
        std::fs::write(marker, report.unwrap_or("")).unwrap();
    }

    #[test]
    fn a_shell_without_a_history_file_has_no_deletion_target() {
        const CONTENT: &[u8] = b"echo hi\npwd\n";
        let elsewhere = DeletionNotice::StillElsewhere;
        // Without HOME no history file is known, so none can hold the entry.
        let cases = [
            ("/bin/zsh", ".bash_history", true, elsewhere),
            ("/bin/bash", ".zsh_history", true, elsewhere),
            ("/opt/homebrew/bin/nu", ".zsh_history", true, elsewhere),
            ("/bin/zsh", ".bash_history", false, DeletionNotice::NotFound),
        ];
        for (shell, others_file, with_home, expected) in cases {
            let other = temp_history(others_file, CONTENT);
            let home = other.parent().unwrap();
            let marker = home.join("notice");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "terminal::history::tests::history_deletion_child", "--ignored", "--nocapture", "--test-threads=1"])
                .env("LITTY_DELETION_MARKER", &marker)
                .env("SHELL", shell)
                .env("HOME", home)
                .env("HISTFILE", home.join("not_written_yet"))
                .env_remove("XDG_DATA_HOME")
                .stdout(std::process::Stdio::null());
            if !with_home { child.env_remove("HOME"); }
            let status = child.status().unwrap();
            let case = format!("{shell}, HOME set: {with_home}");
            assert_eq!(std::fs::read(&other).unwrap(), CONTENT, "{case}: another shell's file is never changed");
            assert!(status.success(), "{case}: child failed: {status}");
            let notice = std::fs::read_to_string(&marker).expect("child test did not run (wrong --exact path?)");
            assert_eq!(notice, expected.text(), "{case}");
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// Delete `echo hi` in a child running `shell` with this `HISTFILE`; `target` is
    /// the one file it may edit. Returns whether the child passed, and its error or notice.
    fn delete_in_child(shell: &str, home: &Path, histfile: &Path, target: Option<&Path>) -> (bool, Option<String>) {
        let marker = home.join("notice");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "terminal::history::tests::history_deletion_child", "--ignored", "--nocapture", "--test-threads=1"])
            .env("LITTY_DELETION_MARKER", &marker)
            .env("SHELL", shell)
            .env("HOME", home)
            .env("HISTFILE", histfile)
            .env_remove("XDG_DATA_HOME")
            .stdout(std::process::Stdio::null());
        if let Some(target) = target { child.env("LITTY_DELETION_TARGET", target); }
        let passed = child.status().unwrap().success();
        (passed, std::fs::read_to_string(marker).ok())
    }

    /// `HISTFILE` can be inherited from a shell other than the one in the pane.
    #[test]
    fn an_inherited_histfile_of_another_shell_is_only_reported() {
        const CONTENT: &[u8] = b"echo hi\npwd\n";
        let cases = [
            ("/opt/homebrew/bin/fish", ".zsh_history", None),
            ("/opt/homebrew/bin/nu", ".zsh_history", None),
            // Those two never write text.
            ("/usr/bin/ksh93", ".sh_history", None),
            ("/usr/bin/mksh", ".histfile", None),
            ("/bin/zsh", ".bash_history", None),
            ("/bin/bash", ".zsh_history", None),
            // The running shell's own default file is edited instead.
            ("/bin/zsh", ".bash_history", Some(".zsh_history")),
            ("/bin/bash", ".zsh_history", Some(".bash_history")),
        ];
        let mut edited = Vec::new();
        for (shell, others_file, own_file) in cases {
            let other = temp_history(others_file, CONTENT);
            let home = other.parent().unwrap();
            let own = own_file.map(|name| home.join(name));
            if let Some(own) = &own { std::fs::write(own, CONTENT).unwrap(); }
            let (passed, notice) = delete_in_child(shell, home, &other, own.as_deref());
            let case = format!("{shell} with HISTFILE={others_file}, own file: {own_file:?}");
            if std::fs::read(&other).unwrap() != CONTENT {
                edited.push(case);
            } else {
                assert!(passed, "{case}: child failed");
                assert_eq!(notice.as_deref(), Some(DeletionNotice::StillElsewhere.text()), "{case}");
                if let Some(own) = &own { assert_eq!(std::fs::read(own).unwrap(), b"pwd\n", "{case}"); }
            }
            std::fs::remove_dir_all(home).unwrap();
        }
        assert_eq!(edited, Vec::<String>::new(), "another shell's file is never changed");
    }

    #[test]
    fn a_custom_histfile_of_the_running_shell_is_edited() {
        for shell in ["/bin/zsh", "/bin/bash", "/bin/rbash"] {
            let histfile = temp_history(".histfile", b"echo hi\npwd\n");
            let home = histfile.parent().unwrap();
            let (passed, notice) = delete_in_child(shell, home, &histfile, Some(&histfile));
            assert!(passed, "{shell}: child failed");
            assert_eq!(notice.as_deref(), Some(""), "{shell}: nothing is left to report");
            assert_eq!(std::fs::read(&histfile).unwrap(), b"pwd\n", "{shell}");
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// What macOS' `/bin/ksh` (93u+) wrote for `echo hi`, a loop around another
    /// `echo hi`, and `pwd`.
    const KSH93_HISTORY: &[u8] = b"\x81\x01echo hi\n\0\0for i in 1; do\necho hi\ndone\n\0\0pwd\n\0\0";
    /// The format of `writehistline` in mksh's `histrap.c`: `0xFF`, a number, the command.
    const MKSH_HISTORY: &[u8] = b"\xAB\xCD\xFF\0\0\0\x01for i in 1; do\necho hi\ndone\0\xFF\0\0\0\x02pwd\0";

    #[test]
    fn ksh93_records_are_read_whole() {
        let list = |content: &[u8]| {
            let path = temp_history(".sh_history", content);
            let mut out = VecDeque::new();
            parse_history_file_dedup(&path, &mut HashSet::new(), &mut out, MAX_HISTORY_ITEMS).unwrap();
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
            Vec::from(out)
        };
        assert_eq!(list(KSH93_HISTORY), ["pwd", "for i in 1; do\necho hi\ndone", "echo hi"]);
        // As `/bin/ksh` wrote them: an odd length needs no second NUL, a line can
        // end in a backslash, and `#123` is a command, not the time of the next one.
        assert_eq!(list(b"\x81\x01ls\n\0echo a \\\nb\n\0echo \xC3\xA9\n\0\0#123\n\0"), ["#123", "echo é", "echo a \\\nb", "ls"]);
        // About every 2 KiB it writes the number of the next command, in three
        // bytes that can be anything: here 10, 256 and 0x0A6C73.
        for number in [b"\0\0\x0A", b"\0\x01\0", b"\x0Als"] {
            let content = [&b"\x81\x01pwd\n\0\0\x82\0"[..], number, b"\0ls\n\0"].concat();
            assert_eq!(list(&content), ["ls", "pwd"], "{number:?}");
        }
        // A record that is still being written, and a file with none.
        assert_eq!(list(b"\x81\x01pwd\n\0\0echo un"), ["echo un", "pwd"]);
        assert_eq!(list(b"\x81\x01pwd\n\0\0\x82\0\0"), ["pwd"]);
        assert_eq!(list(b"\x81\x01"), Vec::<String>::new());
    }

    #[test]
    fn a_command_in_a_ksh93_file_is_still_elsewhere_only_as_a_whole() {
        let path = temp_history(".sh_history", b"\x81\x01for i in 1; do\necho hi\ndone\n\0\0pwd\n\0\0");
        for (command, expected) in [
            ("for i in 1; do\necho hi\ndone", DeletionNotice::StillElsewhere),
            ("pwd", DeletionNotice::StillElsewhere),
            ("echo hi", DeletionNotice::NotFound),
        ] {
            let result = delete_command(command, DeletionFiles::default(), || vec![path.clone()]);
            assert_eq!(result, Ok(Some(expected)), "{command:?}");
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Shells take the variable as it is: `.histfile ` is another file.
    #[test]
    fn blanks_around_histfile_are_part_of_its_name() {
        const CONTENT: &[u8] = b"echo hi\npwd\n";
        let trimmed = temp_history(".histfile", CONTENT);
        let home = trimmed.parent().unwrap();
        let histfile = home.join(".histfile ");
        let (passed, notice) = delete_in_child("/bin/zsh", home, &histfile, None);
        assert_eq!(std::fs::read(&trimmed).unwrap(), CONTENT, "a file the shell does not use");
        assert!(passed);
        assert_eq!(notice.as_deref(), Some(DeletionNotice::NotFound.text()));
        std::fs::write(&histfile, CONTENT).unwrap();
        let (passed, notice) = delete_in_child("/bin/zsh", home, &histfile, Some(&histfile));
        assert!(passed);
        assert_eq!(notice.as_deref(), Some(""));
        assert_eq!(std::fs::read(&histfile).unwrap(), b"pwd\n");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_binary_ksh_history_is_refused_and_the_reason_is_reported() {
        let refused = deletion_error_text(&NotEditable::BinaryKsh.into());
        for (shell, name, content) in [
            ("/bin/ksh", ".sh_history", KSH93_HISTORY),
            ("/usr/bin/ksh93", ".sh_history", KSH93_HISTORY),
            ("/usr/bin/ksh93", ".histfile", KSH93_HISTORY),
            ("/bin/mksh", ".mksh_history", MKSH_HISTORY),
            // Inherited under a neutral name.
            ("/bin/bash", ".histfile", KSH93_HISTORY),
        ] {
            let histfile = temp_history(name, content);
            let home = histfile.parent().unwrap();
            let (passed, report) = delete_in_child(shell, home, &histfile, Some(&histfile));
            let case = format!("{shell}, {name}");
            assert_eq!(std::fs::read(&histfile).unwrap(), content, "{case}: not a byte may change");
            assert!(passed, "{case}: child failed");
            assert_eq!(report.as_deref(), Some(refused), "{case}");
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// A deletion rewrites the file a symlink leads to, so that one counts too.
    #[test]
    fn a_symlink_is_followed_only_to_a_file_of_the_running_shell() {
        const CONTENT: &[u8] = b"echo hi\npwd\n";
        let mut wrong = Vec::new();
        for (shell, link, file, own) in [
            ("/bin/bash", ".histfile", ".zsh/cache/history", false),
            ("/bin/zsh", ".histfile", ".bash_history", false),
            // The link says it is the shell's own, the file says it is not.
            ("/bin/bash", ".bash_history", ".zsh/cache/history", false),
            ("/bin/zsh", ".zsh_history", ".config/bash/history", false),
            ("/bin/zsh", ".histfile", ".zsh/cache/history", true),
            // Dotfiles repositories.
            ("/bin/bash", ".histfile", "dotfiles/shell/history", true),
            ("/bin/bash", ".bash_history", "dotfiles/shell/history", true),
            ("/bin/zsh", ".zsh_history", "dotfiles/zsh/history", true),
        ] {
            // The default names are used without the variable as well.
            for histfile in if link == ".histfile" { vec![link] } else { vec![link, "missing"] } {
                let marker = temp_history("unused", b"");
                let home = marker.parent().unwrap();
                let (link, file) = (home.join(link), home.join(file));
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, CONTENT).unwrap();
                std::os::unix::fs::symlink(&file, &link).unwrap();
                let (passed, report) = delete_in_child(shell, home, &home.join(histfile), own.then_some(&link));
                let content = std::fs::read(&file).unwrap();
                let expected = if own { (&b"pwd\n"[..], "") } else {
                    // Only a default file is the shell's although it links elsewhere.
                    let notice = if link.ends_with(".histfile") { DeletionNotice::StillElsewhere } else { DeletionNotice::LinkedElsewhere };
                    (CONTENT, notice.text())
                };
                if !passed || (&content[..], report.as_deref()) != (expected.0, Some(expected.1)) {
                    wrong.push(format!("{shell}, HISTFILE={histfile}: {} -> {}, own: {own}, edited: {}",
                        link.strip_prefix(home).unwrap().display(), file.strip_prefix(home).unwrap().display(), content != CONTENT));
                }
                assert!(link.is_symlink(), "the link itself is never replaced");
                std::fs::remove_dir_all(home).unwrap();
            }
        }
        assert_eq!(wrong, Vec::<String>::new());
    }

    #[test]
    fn a_history_file_that_cannot_be_read_is_an_error() {
        let failed = deletion_error_text(&std::io::Error::other("any"));
        // A directory and a link to itself fail to read for root as well.
        let cases = [
            ("/bin/zsh", ".zsh_history", ".config/bash/history", "missing"),
            ("/bin/bash", ".bash_history", ".zsh/history", "missing"),
            ("/bin/zsh", ".zsh_history", ".zsh_history", "missing"),
            ("/bin/ksh93", ".sh_history", ".ksh/history", ".sh_history"),
            ("/bin/mksh", ".histfile", "history", ".histfile"),
            ("/bin/mksh", ".histfile", ".histfile", ".histfile"),
        ];
        for (shell, link, leads_to, histfile) in cases {
            let marker = temp_history("unused", b"");
            let home = marker.parent().unwrap();
            let (link, leads_to) = (home.join(link), home.join(leads_to));
            if link != leads_to { std::fs::create_dir_all(&leads_to).unwrap(); }
            std::os::unix::fs::symlink(&leads_to, &link).unwrap();
            let (passed, report) = delete_in_child(shell, home, &home.join(histfile), None);
            let case = format!("{shell}: {} -> {}", link.display(), leads_to.display());
            assert_eq!(report.as_deref(), Some(failed), "{case}");
            assert!(passed, "{case}: child failed");
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// The file can be read again when the deletion looks for the command, but by
    /// then nobody knows whose it is.
    #[test]
    fn a_file_that_could_not_be_judged_is_never_edited() {
        const CONTENT: &[u8] = b"echo hi\npwd\n";
        for (shell, name, histfile) in [
            ("/bin/ksh93", ".sh_history", true),
            ("/bin/mksh", ".histfile", true),
            ("/bin/zsh", ".histfile", true),
            ("/bin/zsh", ".zsh_history", false),
            ("/bin/bash", ".bash_history", false),
        ] {
            let marker = temp_history("unused", b"");
            let home = marker.parent().unwrap();
            let path = home.join(name);
            std::os::unix::fs::symlink(&path, &path).unwrap();
            let files = history_files_of(shell, histfile.then(|| path.to_str().unwrap().to_string()), Some(home.to_owned()), None);
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, CONTENT).unwrap();
            let result = delete_command("echo hi", files, Vec::new);
            assert_eq!(std::fs::read(&path).unwrap(), CONTENT, "{shell}, {name}");
            assert!(result.is_err(), "{shell}, {name}: {result:?}");
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// fish can have a file under `$HOME` and one under `$XDG_DATA_HOME`. The
    /// deletion must not sound undone when one of them no longer has the entry,
    /// nor complete when the other could not be read or changed.
    #[test]
    fn a_deletion_from_only_one_of_two_files_says_so() {
        const CONTENT: &[u8] = b"- cmd: echo hi\n  when: 1\n- cmd: pwd\n  when: 2\n";
        const KEPT: &[u8] = b"- cmd: pwd\n  when: 2\n";
        #[derive(Debug)]
        enum Broken { LoopHome, LoopXdg, DirectoryXdg, BinaryXdg, UnreadableLinkXdg }
        use Broken::*;
        for (broken, held, expected) in [
            (LoopHome, true, PARTLY_DELETED),
            (LoopXdg, true, PARTLY_DELETED),
            (DirectoryXdg, true, PARTLY_DELETED),
            (BinaryXdg, true, PARTLY_DELETED),
            (UnreadableLinkXdg, true, PARTLY_DELETED),
            // Nothing left the readable file, so nothing was deleted.
            (LoopHome, false, deletion_error_text(&std::io::Error::other("any"))),
            (LoopXdg, false, deletion_error_text(&std::io::Error::other("any"))),
        ] {
            let case = format!("{broken:?}, in the good file: {held}");
            let marker = temp_history("unused", b"");
            let home = marker.parent().unwrap();
            let in_home = home.join(".local/share/fish/fish_history");
            let in_xdg = home.join("xdg/fish/fish_history");
            for file in [&in_home, &in_xdg] { std::fs::create_dir_all(file.parent().unwrap()).unwrap(); }
            let (good, bad) = if matches!(broken, LoopHome) { (&in_xdg, &in_home) } else { (&in_home, &in_xdg) };
            std::fs::write(good, if held { CONTENT } else { KEPT }).unwrap();
            match broken {
                LoopHome | LoopXdg => std::os::unix::fs::symlink(bad, bad).unwrap(),
                DirectoryXdg => std::fs::create_dir(bad).unwrap(),
                BinaryXdg => std::fs::write(bad, KSH93_HISTORY).unwrap(),
                UnreadableLinkXdg => {
                    let other = home.join("bash/history");
                    std::fs::create_dir_all(&other).unwrap();
                    std::os::unix::fs::symlink(&other, bad).unwrap();
                }
            }
            let xdg = home.join("xdg").to_str().unwrap().to_string();
            let files = history_files_of("/usr/bin/fish", None, Some(home.to_owned()), Some(xdg));
            assert_eq!(delete_command("echo hi", files, Vec::new), Err(expected), "{case}");
            assert_eq!(std::fs::read(good).unwrap(), KEPT, "{case}");
            std::fs::remove_dir_all(home).unwrap();
        }
        assert!(!PARTLY_DELETED.contains("Unable to save") && PARTLY_DELETED.contains("may still have"));
    }

    /// `/var` is a symlink on macOS, and a home directory can be one anywhere.
    #[test]
    fn a_symlinked_home_directory_does_not_say_whose_a_histfile_is() {
        let marker = temp_history("unused", b"");
        let base = marker.parent().unwrap();
        let (real, home) = (base.join("fish"), base.join("home"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &home).unwrap();
        for (shell, name) in [("/bin/bash", ".histfile"), ("/bin/zsh", ".cache/history")] {
            let histfile = home.join(name);
            std::fs::create_dir_all(histfile.parent().unwrap()).unwrap();
            std::fs::write(&histfile, "echo hi\npwd\n").unwrap();
            let (passed, report) = delete_in_child(shell, &home, &histfile, Some(&histfile));
            assert!(passed, "{shell}: child failed");
            assert_eq!(report.as_deref(), Some(""), "{shell}");
            assert_eq!(std::fs::read(&histfile).unwrap(), b"pwd\n", "{shell}");
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn the_home_directory_does_not_say_whose_a_histfile_is() {
        for (shell, home, path, own) in [
            ("/bin/bash", "/home/fish", "/home/fish/.histfile", true),
            ("/bin/bash", "/home/fish", "/home/fish/.cache/history", true),
            ("/bin/bash", "/home/fish", "/home/fish/.zsh/cache/history", false),
            ("/bin/zsh", "/srv/bash/u", "/srv/bash/u/.cache/x/history", true),
            // Without HOME every directory counts: when in doubt, no edit.
            ("/bin/bash", "", "/home/fish/.cache/history", false),
        ] {
            assert_eq!(histfile_name_of(shell, Path::new(path), Path::new(home)).is_some(), own, "{shell}, HOME={home}, {path}");
        }
    }

    #[test]
    fn a_histfile_is_the_running_shells_own_unless_it_names_another() {
        let cases = [
            ("/bin/rbash", "/home/u/.histfile", true),
            ("/bin/rbash", "/home/u/.bash_history", true),
            ("/bin/rbash", "/home/u/.zsh_history", false),
            // The nearest directory that names a shell decides.
            ("/bin/zsh", "/home/u/.zsh/cache/history", true),
            ("/bin/zsh", "/home/u/.config/zsh/a/b/history", true),
            ("/bin/bash", "/home/u/.zsh/bash/x/history", true),
            ("/bin/zsh", "/home/u/.bash/x/.zsh_history", true),
            ("/bin/zsh", "/home/u/bashir/x/history", true),
            ("/bin/bash", "/home/u/.zsh/cache/history", false),
            ("/bin/rbash", "/home/u/.zsh/cache/history", false),
            ("/bin/ksh", "/home/u/.zsh/cache/history", false),
            ("/bin/sh", "/home/u/.zsh/cache/history", false),
            ("/bin/bash", "/home/u/.config/zsh/a/b/history", false),
            ("/bin/bash", "/home/u/.local/share/fish/x/history", false),
            ("/bin/zsh", "/home/u/.zsh/bash/x/history", false),
            ("/bin/bash", "/etc/zsh/cache/history", false),
            // Whether the file is binary is checked as well (`is_own_histfile`).
            ("/bin/ksh93", "/home/u/.sh_history", true),
            ("/bin/mksh", "/home/u/.bash_history", false),
            ("/bin/zsh", "/home/u/.histfile", true),
            ("/bin/bash", "/home/u/.histfile", true),
            ("/bin/sh", "/home/u/.histfile", true),
            ("/bin/ksh", "/home/u/.histfile", true),
            ("/bin/zsh", "/home/u/.cache/zsh/history", true),
            ("/bin/zsh", "/home/u/.zhistory", true),
            ("/bin/zsh", "/home/u/.zsh_history", true),
            ("/bin/bash", "/home/u/.bash_history", true),
            ("/bin/bash", "/home/u/.bash_sessions/x.history", true),
            ("/bin/ksh", "/home/u/.ksh_history", true),
            ("/bin/ksh", "/home/u/.sh_history", true),
            ("/bin/sh", "/home/u/.sh_history", true),
            // Names both: its own.
            ("/bin/zsh", "/home/u/.config/zsh/bash_history", true),
            // Only whole words in the directory name count.
            ("/bin/zsh", "/home/bashir/.histfile", true),
            ("/bin/bash", "/home/fisher/.histfile", true),
            ("/bin/bash", "/home/u/.zsh_history", false),
            ("/bin/bash", "/home/u/.zhistory", false),
            ("/bin/bash", "/home/u/.cache/zsh/history", false),
            ("/bin/bash", "/home/u/fish_history", false),
            ("/bin/zsh", "/home/u/.bash_history", false),
            ("/bin/zsh", "/home/u/.bash_sessions/x.history", false),
            ("/bin/bash", "/home/u/.ksh_history", false),
            ("/bin/zsh", "/home/u/.ksh_history", false),
            ("/bin/bash", "/home/u/.config/ksh/history", false),
            ("/bin/bash", "/home/u/.sh_history", false),
            ("/bin/zsh", "/home/u/.sh_history", false),
            ("/bin/sh", "/home/u/.bash_history", false),
            ("/bin/ksh", "/home/u/.bash_history", false),
            // These do not use the variable.
            ("/opt/homebrew/bin/fish", "/home/u/.histfile", false),
            ("/opt/homebrew/bin/fish", "/home/u/fish_history", false),
            ("/opt/homebrew/bin/nu", "/home/u/.histfile", false),
            ("", "/home/u/.histfile", false),
        ];
        let wrong: Vec<_> = cases.into_iter().filter(|(shell, path, own)| histfile_name_of(shell, Path::new(path), Path::new("/home/u")).is_some() != *own).collect();
        assert_eq!(wrong, [], "(shell, HISTFILE, expected)");
    }

    fn highlight(query: &str, text: &str) -> Option<Vec<usize>> {
        match_fzf_terms(&parse_fzf_query(query), text, 0).map(|m| m.match_indices)
    }

    /// Asserts that every highlighted index is in range and picks out `expected`.
    fn assert_highlights(query: &str, text: &str, expected: &str) {
        let n = text.chars().count();
        let idx = highlight(query, text).unwrap_or_else(|| panic!("{query:?} must match {text:?}"));
        assert!(idx.iter().all(|&i| i < n), "{query:?} on {text:?}: indices {idx:?} out of range (len {n})");
        let picked: String = idx.iter().filter_map(|&i| text.chars().nth(i)).collect();
        assert_eq!(picked, expected, "{query:?} on {text:?}: indices {idx:?} point at the wrong chars");
    }

    // U+0130 lowercases to two chars ("i" + U+0307), so lowercased char positions
    // drift from original ones; indices must be mapped back.
    #[test]
    fn unicode_expanding_lowercase_exact_highlights_original_chars() {
        assert_highlights("'foo", "\u{130}\u{130}\u{130} foo", "foo");
    }

    #[test]
    fn unicode_expanding_lowercase_exact_does_not_panic() {
        assert_highlights("'foo", "\u{130}\u{130}\u{130}\u{130}foo", "foo");
    }

    #[test]
    fn unicode_expanding_lowercase_fuzzy_contiguous_does_not_panic() {
        assert_highlights("foo", "\u{130}\u{130}\u{130}\u{130}foo", "foo");
    }

    #[test]
    fn unicode_expanding_lowercase_fuzzy_subsequence_highlights_original_chars() {
        assert_highlights("foo", "\u{130}\u{130}\u{130} f-o-o", "foo");
    }

    #[test]
    fn unicode_expanding_lowercase_prefix_and_suffix_highlight_original_chars() {
        assert_highlights("foo$", "\u{130}\u{130}\u{130} foo", "foo");
        assert_eq!(highlight("^foo", "foo \u{130}\u{130}").unwrap(), vec![0, 1, 2]);
    }

    #[test]
    fn unicode_expanding_lowercase_pattern_matching_expanded_char_highlights_it_once() {
        // Pattern "i\u{307}" is the 2-char lowercase of U+0130: one original char.
        assert_eq!(highlight("^i\u{307}", "\u{130}foo").unwrap(), vec![0]);
        assert_eq!(highlight("i\u{307}$", "fo\u{130}").unwrap(), vec![2]);
        assert_eq!(highlight("'i\u{307}", "ab\u{130}cd").unwrap(), vec![2]);
    }

    #[test]
    fn unicode_expanding_lowercase_word_boundary_uses_original_text() {
        // A match right after a separator scores higher than one inside a word,
        // also when an expanding char precedes it.
        let after_sep = match_fzf_terms(&parse_fzf_query("'foo"), "\u{130}\u{130} foo", 0).unwrap().score;
        let inside = match_fzf_terms(&parse_fzf_query("'foo"), "\u{130}\u{130}xfoo", 0).unwrap().score;
        assert!(after_sep > inside, "boundary bonus lost: {after_sep} <= {inside}");
    }

    #[test]
    fn unicode_non_expanding_text_keeps_char_indices() {
        assert_highlights("'foo", "\u{65e5}\u{672c} foo", "foo");
        assert_highlights("foo", "\u{65e5}\u{672c} f-o-o", "foo");
    }
}
