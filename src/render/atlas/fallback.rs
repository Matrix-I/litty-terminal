//! System fallback faces for codepoints no configured font covers, resolved
//! outside the grid lock.
//!
//! Glyphs are rasterized while the renderer holds a pane's grid `Mutex`, so
//! [`FallbackFaces::lookup`] answers from memory only: a codepoint seen for the
//! first time is queued and reported [`Lookup::Pending`]. The renderer calls
//! [`FallbackFaces::resolve_pending`] once the lock is released; that is the
//! only place the font matcher runs or a font file is opened, and each file is
//! opened once however many codepoints resolve to it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Hard cap on remembered codepoints. When the map is full, resolved entries
/// are forgotten (faces stay open, so re-resolving opens no file) as long as at
/// most half of it is queued, which keeps a miss amortized O(1). With more
/// queued than that (thousands of new codepoints in one frame), a further
/// unseen codepoint is answered `NoFace` without being queued: it draws blank
/// until the atlas evicts its slot, instead of growing the map or the queue.
const MAX_CHARS: usize = 4096;
/// Open faces kept between batches; sessions rarely need more than a few. One
/// batch may open more (every face it resolves stays valid until it ends);
/// the excess is dropped before the next batch resolves.
const MAX_FACES: usize = 32;

/// What [`FallbackFaces::lookup`] knows about a codepoint.
pub(super) enum Lookup<'a, F> {
    /// The fallback face that has a glyph for it.
    Face(&'a F),
    /// No system font has a glyph for it.
    NoFace,
    /// Not resolved yet: queued for [`FallbackFaces::resolve_pending`].
    Pending,
}

#[derive(Clone, Copy)]
enum Entry {
    Pending,
    NoFace,
    Face(u16),
}

/// The system font matcher and loader: `resolve` maps a codepoint to a match
/// (`M`, a font file path on Linux), `key` names the face it denotes, `load`
/// opens it unless a face with that key is open, `has_glyph` checks the face.
pub(super) struct Resolver<F, M> {
    pub resolve: fn(char) -> Option<M>,
    pub key: fn(&M) -> &str,
    pub load: fn(M) -> Option<F>,
    pub has_glyph: fn(&F, char) -> bool,
}

pub(super) struct FallbackFaces<F, M> {
    resolver: Resolver<F, M>,
    chars: HashMap<char, Entry>,
    faces: Vec<(Box<str>, F)>,
    /// Codepoints queued by `lookup`, each once (its entry is `Pending`).
    pending: Vec<char>,
}

impl<F, M> FallbackFaces<F, M> {
    pub(super) fn new(resolver: Resolver<F, M>) -> Self {
        Self { resolver, chars: HashMap::new(), faces: Vec::new(), pending: Vec::new() }
    }

    /// The fallback face for `ch`, from memory only: never runs the matcher or
    /// opens a file. An unseen codepoint is queued and reported `Pending`.
    pub(super) fn lookup(&mut self, ch: char) -> Lookup<'_, F> {
        match self.chars.get(&ch).copied() {
            Some(Entry::Face(i)) => Lookup::Face(&self.faces[i as usize].1),
            Some(Entry::NoFace) => Lookup::NoFace,
            Some(Entry::Pending) => Lookup::Pending,
            None => {
                if self.chars.len() >= MAX_CHARS {
                    if self.pending.len() > MAX_CHARS / 2 {
                        return Lookup::NoFace;
                    }
                    // Frees at least half the map, so this runs at most once
                    // per `MAX_CHARS / 2` new codepoints.
                    self.chars.retain(|_, e| matches!(e, Entry::Pending));
                }
                self.chars.insert(ch, Entry::Pending);
                self.pending.push(ch);
                Lookup::Pending
            }
        }
    }

    /// Forget the codepoints no face was found for, so that each is matched
    /// again: a font was installed. Open faces stay.
    pub(super) fn forget_missing(&mut self) {
        self.chars.retain(|_, e| !matches!(e, Entry::NoFace));
    }

    /// True while some codepoint waits for [`Self::resolve_pending`].
    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Resolve every queued codepoint: blocking font matching and file I/O,
    /// so call it without the grid lock. A face already open for the matched
    /// path is reused.
    pub(super) fn resolve_pending(&mut self) {
        if self.faces.len() >= MAX_FACES {
            // Indices into `faces` become invalid: forget the codepoints that
            // use them. Done before the batch, so none it resolves is dropped.
            self.faces.clear();
            self.chars.retain(|_, e| !matches!(e, Entry::Face(_)));
        }
        for ch in std::mem::take(&mut self.pending) {
            let entry = self.resolve_one(ch);
            self.chars.insert(ch, entry);
        }
    }

    fn resolve_one(&mut self, ch: char) -> Entry {
        let Some(found) = (self.resolver.resolve)(ch) else { return Entry::NoFace };
        let key = (self.resolver.key)(&found);
        let index = match self.faces.iter().position(|(k, _)| **k == *key) {
            Some(i) => i,
            None => {
                let key: Box<str> = key.into();
                let Some(face) = (self.resolver.load)(found) else { return Entry::NoFace };
                self.faces.push((key, face));
                self.faces.len() - 1
            }
        };
        if (self.resolver.has_glyph)(&self.faces[index].1, ch)
            && let Ok(index) = u16::try_from(index)
        {
            Entry::Face(index)
        } else {
            Entry::NoFace
        }
    }
}

/// One font face opened on first use, outside the grid lock: like
/// [`FallbackFaces`] but for a single fixed font (the color emoji font).
/// Only the Linux backend has one (CoreText draws color emoji itself).
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) struct DeferredFace<F> {
    face: OnceLock<F>,
    wanted: AtomicBool,
    /// The face failed to open.
    missing: AtomicBool,
    load: fn() -> Option<F>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl<F> DeferredFace<F> {
    pub(super) const fn new(load: fn() -> Option<F>) -> Self {
        Self { face: OnceLock::new(), wanted: AtomicBool::new(false), missing: AtomicBool::new(false), load }
    }

    /// The face, from memory only: never opens a file. Before the face is
    /// opened this reports `Pending` and asks [`Self::resolve`] to open it.
    pub(super) fn lookup(&self) -> Lookup<'_, F> {
        match self.face.get() {
            Some(face) => Lookup::Face(face),
            None if self.missing.load(Ordering::Relaxed) => Lookup::NoFace,
            None => {
                self.wanted.store(true, Ordering::Relaxed);
                Lookup::Pending
            }
        }
    }

    /// Open the face once a lookup asked for it (blocking file I/O), so call
    /// it without the grid lock. A face that fails to open is not retried
    /// until [`Self::forget_missing`].
    pub(super) fn resolve(&self) {
        if self.wanted.load(Ordering::Relaxed) && self.face.get().is_none() && !self.missing.load(Ordering::Relaxed) {
            match (self.load)() {
                Some(face) => drop(self.face.set(face)),
                None => self.missing.store(true, Ordering::Relaxed),
            }
        }
    }

    /// Try a face that failed to open again: a font was installed.
    pub(super) fn forget_missing(&self) {
        self.missing.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        static RESOLVED: RefCell<Vec<char>> = const { RefCell::new(Vec::new()) };
        static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// CJK resolves to one file, Greek to another, each mathematical
    /// alphanumeric to its own file, anything else to none.
    fn resolve(ch: char) -> Option<String> {
        RESOLVED.with(|r| r.borrow_mut().push(ch));
        match ch {
            '\u{4E00}'..='\u{9FFF}' => Some("/fonts/cjk.ttc".into()),
            'α'..='ω' => Some("/fonts/greek.ttf".into()),
            '\u{1D400}'..='\u{1D7FF}' => Some(format!("/fonts/math-{:X}.ttf", ch as u32)),
            _ => None,
        }
    }

    /// `n` distinct codepoints from Linear B, which `resolve` maps to no font.
    fn unmatched(n: usize) -> impl Iterator<Item = char> {
        (0x10000..0x10000 + n as u32).map(|cp| char::from_u32(cp).unwrap())
    }

    fn math(i: usize) -> char {
        char::from_u32(0x1D400 + i as u32).unwrap()
    }

    fn load(path: String) -> Option<String> {
        OPENED.with(|o| o.borrow_mut().push(path.clone()));
        Some(path)
    }

    fn has_glyph(_face: &String, ch: char) -> bool {
        ch != '龘'
    }

    fn faces() -> FallbackFaces<String, String> {
        RESOLVED.with(|r| r.borrow_mut().clear());
        OPENED.with(|o| o.borrow_mut().clear());
        FallbackFaces::new(Resolver { resolve, key: String::as_str, load, has_glyph })
    }

    fn resolved() -> Vec<char> {
        RESOLVED.with(|r| r.borrow().clone())
    }

    fn opened() -> Vec<String> {
        OPENED.with(|o| o.borrow().clone())
    }

    fn face_of(faces: &mut FallbackFaces<String, String>, ch: char) -> Option<String> {
        match faces.lookup(ch) {
            Lookup::Face(f) => Some(f.clone()),
            Lookup::NoFace | Lookup::Pending => None,
        }
    }

    thread_local! {
        static SINGLE_LOADS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    fn load_single() -> Option<String> {
        SINGLE_LOADS.with(|n| n.set(n.get() + 1));
        Some("/fonts/emoji.ttf".into())
    }

    fn single_loads() -> u32 {
        SINGLE_LOADS.with(std::cell::Cell::get)
    }

    #[test]
    fn a_deferred_face_opens_only_when_resolved_and_only_once() {
        SINGLE_LOADS.with(|n| n.set(0));
        let face = DeferredFace::new(load_single);
        face.resolve();
        assert_eq!(single_loads(), 0, "nothing opened before it is wanted");
        assert!(matches!(face.lookup(), Lookup::Pending));
        assert!(matches!(face.lookup(), Lookup::Pending));
        assert_eq!(single_loads(), 0, "no font file opened while the grid lock may be held");
        face.resolve();
        assert!(matches!(face.lookup(), Lookup::Face(f) if f == "/fonts/emoji.ttf"));
        face.resolve();
        assert_eq!(single_loads(), 1, "opened once");
    }

    #[test]
    fn a_deferred_face_that_fails_to_open_is_not_retried() {
        let face = DeferredFace::<String>::new(|| None);
        assert!(matches!(face.lookup(), Lookup::Pending));
        face.resolve();
        assert!(matches!(face.lookup(), Lookup::NoFace));
    }

    #[test]
    fn a_face_installed_later_is_opened_once_the_miss_is_forgotten() {
        thread_local! {
            static INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        let face = DeferredFace::new(|| INSTALLED.with(std::cell::Cell::get).then(String::new));
        let _ = face.lookup();
        face.resolve();
        INSTALLED.with(|i| i.set(true));
        face.resolve();
        assert!(matches!(face.lookup(), Lookup::NoFace), "no retry on its own");
        face.forget_missing();
        assert!(matches!(face.lookup(), Lookup::Pending));
        face.resolve();
        assert!(matches!(face.lookup(), Lookup::Face(_)));
    }

    #[test]
    fn forgetting_the_missing_keeps_the_faces_found() {
        let mut faces = faces();
        for ch in ['中', '\u{E000}'] {
            let _ = faces.lookup(ch);
        }
        faces.resolve_pending();
        faces.forget_missing();
        assert_eq!(face_of(&mut faces, '中').as_deref(), Some("/fonts/cjk.ttc"));
        assert!(matches!(faces.lookup('\u{E000}'), Lookup::Pending), "matched again");
        assert_eq!(opened().len(), 1, "no file reopened");
    }

    #[test]
    fn lookup_never_matches_or_opens_fonts_it_only_queues() {
        let mut faces = faces();
        assert!(matches!(faces.lookup('中'), Lookup::Pending));
        assert!(matches!(faces.lookup('中'), Lookup::Pending), "still pending, queued once");
        assert!(matches!(faces.lookup('α'), Lookup::Pending));
        assert_eq!(resolved(), [], "no font matching while the grid lock may be held");
        assert_eq!(opened(), Vec::<String>::new(), "no font file opened while the grid lock may be held");
        assert!(faces.has_pending());
    }

    #[test]
    fn resolving_opens_each_fallback_file_once() {
        let mut faces = faces();
        for ch in ['中', '文', 'α'] {
            let _ = faces.lookup(ch);
        }
        faces.resolve_pending();
        assert!(!faces.has_pending());
        assert_eq!(resolved(), ['中', '文', 'α'], "each queued codepoint matched once");
        assert_eq!(opened(), ["/fonts/cjk.ttc", "/fonts/greek.ttf"], "two codepoints share one open face");
        assert_eq!(face_of(&mut faces, '中').as_deref(), Some("/fonts/cjk.ttc"));
        assert_eq!(face_of(&mut faces, '文').as_deref(), Some("/fonts/cjk.ttc"));

        // A later miss resolving to an open file reuses it.
        let _ = faces.lookup('字');
        faces.resolve_pending();
        assert_eq!(opened().len(), 2, "the CJK face is not reopened");
        assert_eq!(face_of(&mut faces, '字').as_deref(), Some("/fonts/cjk.ttc"));
        assert_eq!(resolved().len(), 4, "repeat lookups hit memory");
    }

    #[test]
    fn unmatched_codepoints_and_faces_without_the_glyph_resolve_to_no_face() {
        let mut faces = faces();
        let _ = faces.lookup('\u{E000}');
        let _ = faces.lookup('龘');
        faces.resolve_pending();
        assert!(matches!(faces.lookup('\u{E000}'), Lookup::NoFace));
        assert!(matches!(faces.lookup('龘'), Lookup::NoFace));
        assert!(!faces.has_pending(), "a known miss is not queued again");
        assert_eq!(resolved().len(), 2);
    }

    #[test]
    fn a_full_map_forgets_resolved_codepoints_and_keeps_queued_ones() {
        let mut faces = faces();
        for ch in unmatched(MAX_CHARS - 1) {
            let _ = faces.lookup(ch);
        }
        faces.resolve_pending();
        let _ = faces.lookup('α'); // fills the map
        assert_eq!(faces.chars.len(), MAX_CHARS);
        let _ = faces.lookup('中'); // over the cap: resolved entries are dropped, 'α' stays queued
        assert_eq!(faces.chars.len(), 2, "only the queued codepoints are left");
        assert!(matches!(faces.lookup('α'), Lookup::Pending));
        faces.resolve_pending();
        assert_eq!(face_of(&mut faces, 'α').as_deref(), Some("/fonts/greek.ttf"));
        assert_eq!(face_of(&mut faces, '中').as_deref(), Some("/fonts/cjk.ttc"));
    }

    #[test]
    fn a_full_queue_answers_no_face_without_growing() {
        let mut faces = faces();
        for ch in unmatched(MAX_CHARS) {
            let _ = faces.lookup(ch);
        }
        assert!(matches!(faces.lookup('中'), Lookup::NoFace), "hard cap: not queued");
        assert_eq!((faces.chars.len(), faces.pending.len()), (MAX_CHARS, MAX_CHARS));
        assert_eq!(resolved(), [], "still no font matching under the lock");
        faces.resolve_pending();
        assert!(matches!(faces.lookup('中'), Lookup::Pending), "queued once there is room");
        faces.resolve_pending();
        assert_eq!(face_of(&mut faces, '中').as_deref(), Some("/fonts/cjk.ttc"));
    }

    #[test]
    fn one_batch_over_the_face_cap_keeps_every_codepoint_it_resolved() {
        let mut faces = faces();
        let n = MAX_FACES + 8;
        for i in 0..n {
            let _ = faces.lookup(math(i));
        }
        faces.resolve_pending();
        assert_eq!(opened().len(), n);
        for i in 0..n {
            assert!(matches!(faces.lookup(math(i)), Lookup::Face(_)), "{i} resolved, not dropped mid-batch");
        }
        assert!(!faces.has_pending(), "nothing waits for another frame");

        // The excess is trimmed before the next batch, which resolves again.
        let _ = faces.lookup(math(n));
        faces.resolve_pending();
        assert_eq!(faces.faces.len(), 1, "faces from earlier batches were dropped first");
        assert_eq!(face_of(&mut faces, math(n)), Some(format!("/fonts/math-{:X}.ttf", 0x1D400 + n)));
        assert!(matches!(faces.lookup(math(0)), Lookup::Pending), "a dropped codepoint is resolved again on its next miss");
    }
}
