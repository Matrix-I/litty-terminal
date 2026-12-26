//! Automatic shell integration: the scripts under `src/shell/` are embedded in
//! the binary, written to `~/.cache/litty/shell-integration/<version>/`, and
//! loaded into the shell without touching the user's dotfiles:
//!
//! - zsh: `ZDOTDIR` points at a `.zshenv` that restores the user's `ZDOTDIR`.
//! - bash: `bash --rcfile <script>`; the script loads the login startup files.
//! - fish, nushell: an `XDG_DATA_DIRS` entry with `fish/vendor_conf.d/` and
//!   `nushell/vendor/autoload/`.
//! - elvish: the same entry puts `elvish/lib/litty.elv` on the module path;
//!   elvish has no autoload, so `use litty` in `rc.elv` enables it.
//!
//! The scripts emit OSC 133 prompt marks and OSC 7 directories. Those that the
//! AI assistant relies on carry the pane's token, which says that this shell
//! sent them: `778;<token>;...`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIntegration {
    Detect,
    None,
    Zsh,
    Bash,
    Fish,
    Nushell,
    Elvish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellFeatures {
    pub cursor: bool,
    pub sudo: bool,
    pub title: bool,
}

/// What a new shell is started with: how to integrate, which features, the AI
/// trigger word its scripts define (empty = AI invocation off), and the token
/// that its marks carry (empty = none of them is trusted).
pub type ShellSetup = (ShellIntegration, ShellFeatures, String, String);

/// Hands the pane's token to the scripts, which take it out of the environment.
/// Zsh and Bash run them before the user's startup files. Fish runs `conf.d`
/// files that sort earlier first, and nushell its `env.nu` and `config.nu`: these,
/// and the programs that they start, can see it.
const TOKEN_ENV: &str = "LITTY_PANE_TOKEN";

const ZSHENV: &str = include_str!("../shell/zshenv");
const ZSH: &str = include_str!("../shell/litty-integration.zsh");
const BASH: &str = include_str!("../shell/litty.bash");
const FISH: &str = include_str!("../shell/litty-integration.fish");
const NU: &str = include_str!("../shell/litty.nu");
const ELVISH: &str = include_str!("../shell/litty.elv");

/// How to start a shell with the integration loaded.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Injection {
    /// Replaces the login-shell `argv` when set (bash needs `--rcfile`).
    pub argv: Option<Vec<String>>,
    /// Variables to set; any inherited variable with the same name is dropped.
    pub env: Vec<(String, String)>,
}

/// Which shell to integrate with: the configured one, or detected from the
/// shell's file name.
fn shell_kind(shell_name: &str, configured: ShellIntegration) -> Option<ShellIntegration> {
    match configured {
        ShellIntegration::None => None,
        ShellIntegration::Detect => match shell_name {
            "zsh" => Some(ShellIntegration::Zsh),
            "bash" => Some(ShellIntegration::Bash),
            "fish" => Some(ShellIntegration::Fish),
            "nu" => Some(ShellIntegration::Nushell),
            "elvish" => Some(ShellIntegration::Elvish),
            _ => None,
        },
        explicit => Some(explicit),
    }
}

/// The injection for `shell_name`, or `None` when the shell is not supported or
/// the scripts could not be written. `get_env` reads the inherited environment.
pub fn prepare(shell_name: &str, configured: ShellIntegration, token: &str, get_env: impl Fn(&str) -> Option<String>) -> Option<Injection> {
    let kind = shell_kind(shell_name, configured)?;
    let dir = scripts_dir()?;
    Some(injection(kind, dir, token, get_env))
}

fn injection(kind: ShellIntegration, dir: &Path, token: &str, get_env: impl Fn(&str) -> Option<String>) -> Injection {
    let dir_str = dir.to_string_lossy().into_owned();
    let mut env = vec![("LITTY_SHELL_INTEGRATION_DIR".to_string(), dir_str.clone())];
    // Elvish has no AI support, and its script runs only if `rc.elv` asks for
    // it: nothing would take the token away.
    if !token.is_empty() && kind != ShellIntegration::Elvish {
        env.push((TOKEN_ENV.into(), token.into()));
    }
    let mut argv = None;
    match kind {
        ShellIntegration::Zsh => {
            if let Some(user) = get_env("ZDOTDIR") {
                env.push(("LITTY_ZDOTDIR".into(), user));
            }
            env.push(("ZDOTDIR".into(), format!("{dir_str}/zsh")));
        }
        ShellIntegration::Bash => {
            let script = format!("{dir_str}/bash/litty.bash");
            argv = Some(vec!["bash".to_string(), "--rcfile".to_string(), script]);
            env.push(("LITTY_BASH_INJECT".into(), "1".into()));
        }
        ShellIntegration::Fish | ShellIntegration::Nushell | ShellIntegration::Elvish => {
            let data = format!("{dir_str}/data");
            let rest = get_env("XDG_DATA_DIRS").filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
            env.push(("XDG_DATA_DIRS".into(), format!("{data}:{rest}")));
            env.push(("LITTY_SHELL_INTEGRATION_XDG_DIR".into(), data));
        }
        ShellIntegration::Detect | ShellIntegration::None => {}
    }
    Injection { argv, env }
}

/// Write the scripts once per process into a user-owned cache directory (never
/// a shared `/tmp` path another user could plant files in).
fn scripts_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .filter(|c| !c.is_empty())
            .map_or_else(|| PathBuf::from(&home).join(".cache"), PathBuf::from);
        let dir = cache.join("litty").join("shell-integration").join(env!("CARGO_PKG_VERSION"));
        match write_scripts(&dir) {
            Ok(()) => {
                // Not from a test binary: it is no Litty, so it could take the
                // scripts from one that runs.
                if !cfg!(test) {
                    remove_old_scripts_in_background(cache.join("litty"));
                }
                Some(dir)
            }
            Err(e) => {
                eprintln!("litty: shell integration disabled, cannot write {}: {e}", dir.display());
                None
            }
        }
    })
    .as_deref()
}

fn write_scripts(dir: &Path) -> std::io::Result<()> {
    let files = [
        ("zsh/.zshenv", ZSHENV),
        ("zsh/litty-integration.zsh", ZSH),
        ("bash/litty.bash", BASH),
        ("data/fish/vendor_conf.d/litty-integration.fish", FISH),
        ("data/nushell/vendor/autoload/litty.nu", NU),
        ("data/elvish/lib/litty.elv", ELVISH),
    ];
    for (rel, content) in files {
        let path = dir.join(rel);
        if std::fs::read_to_string(&path).is_ok_and(|old| old == content) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(&path, content)?;
    }
    Ok(())
}

/// `major.minor.patch`, `None` for any other name.
fn parse_version(name: &str) -> Option<[u32; 3]> {
    let mut parts = name.split('.').map(|part| part.parse::<u32>().ok().filter(|n| n.to_string() == part));
    let version = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(version)
}

/// The script folders of versions before `current` in `<litty_cache>/shell-integration`.
/// None through a symlink: what it leads to may not be Litty's.
fn old_script_dirs(litty_cache: &Path, current: &str) -> Vec<PathBuf> {
    let is_real_dir = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let root = litty_cache.join("shell-integration");
    let Some(current) = parse_version(current) else { return Vec::new() };
    if !is_real_dir(litty_cache) || !is_real_dir(&root) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&root) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().and_then(parse_version).is_some_and(|version| version < current))
        .map(|entry| entry.path())
        .filter(|path| is_real_dir(path))
        .collect()
}

/// Remove the scripts older versions left. An older Litty that still runs
/// starts its shells with them and writes them only once, so nothing is removed
/// unless `another_runs` is sure (`Some(false)`) that this Litty is alone.
fn remove_old_scripts(litty_cache: &Path, current: &str, another_runs: impl FnOnce() -> Option<bool>) {
    let old = old_script_dirs(litty_cache, current);
    if old.is_empty() || another_runs() != Some(false) {
        return;
    }
    for dir in old {
        // Does not follow symlinks inside either.
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("litty: cannot remove the old shell scripts {}: {e}", dir.display());
        }
    }
}

/// The first pane does not wait for it. A failure only leaves old files.
fn remove_old_scripts_in_background(litty_cache: PathBuf) {
    let work = move || remove_old_scripts(&litty_cache, env!("CARGO_PKG_VERSION"), another_litty_runs);
    if let Err(e) = std::thread::Builder::new().name("litty-old-scripts".into()).spawn(work) {
        eprintln!("litty: cannot remove old shell scripts: {e}");
    }
}

/// The name of the program that `pid` runs, `None` if the OS does not say.
#[cfg(target_os = "macos")]
fn process_name(pid: libc::pid_t) -> Option<Vec<u8>> {
    let mut name = [0u8; 64];
    // SAFETY: `name` is a writable buffer of the given size.
    let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    usize::try_from(len).ok().filter(|&len| len > 0).map(|len| name[..len.min(name.len())].to_vec())
}

#[cfg(not(target_os = "macos"))]
fn process_name(pid: libc::pid_t) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/comm")).ok().map(|name| name.trim_ascii_end().to_vec())
}

#[cfg(target_os = "macos")]
fn process_ids() -> Option<Vec<libc::pid_t>> {
    // SAFETY: without a buffer the call only returns the number of processes.
    let count = usize::try_from(unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) }).ok().filter(|&n| n > 0)?;
    // Room for those that start meanwhile; a full list may have left some out.
    let mut pids = vec![0 as libc::pid_t; count + 256];
    let bytes = libc::c_int::try_from(std::mem::size_of_val(&pids[..])).ok()?;
    // SAFETY: `pids` is a writable buffer of `bytes` bytes.
    let listed = usize::try_from(unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) }).ok()?;
    if listed == 0 || listed >= pids.len() {
        return None;
    }
    pids.truncate(listed);
    Some(pids)
}

#[cfg(not(target_os = "macos"))]
fn process_ids() -> Option<Vec<libc::pid_t>> {
    let entries = std::fs::read_dir("/proc").ok()?;
    Some(entries.flatten().filter_map(|entry| entry.file_name().to_str()?.parse().ok()).collect())
}

/// Whether `name` is that of an installed Litty, or of the file a release offers
/// by itself (`litty-macos-aarch64`), which the OS may give cut: Linux after 15
/// characters, macOS after 15 or 31.
fn is_litty_name(name: &[u8]) -> bool {
    name == b"litty" || name.starts_with(b"litty-macos-") || name.starts_with(b"litty-linux-")
}

/// Whether another process runs a program with the name of this one, or of a
/// released Litty; `None` when the OS does not tell.
fn another_litty_runs() -> Option<bool> {
    let own_pid = libc::pid_t::try_from(std::process::id()).ok()?;
    let own_name = process_name(own_pid)?;
    let is_litty = |pid| process_name(pid).is_some_and(|name| name == own_name || is_litty_name(&name));
    Some(process_ids()?.into_iter().any(|pid| pid != own_pid && is_litty(pid)))
}

/// Write `content` to a private, uniquely named temp file next to `path` and
/// `rename` it into place, so a shell starting in another window never reads a
/// half-written script and concurrent writers (other processes first-running
/// this version, other threads) never share a temp file.
fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.litty-{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    // `create_new` (O_EXCL) never writes through a pre-planted file or symlink.
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp)?;
    let written = file.write_all(content.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        // Another process may have installed the same content meanwhile.
        if std::fs::read_to_string(path).is_ok_and(|now| now == content) {
            return Ok(());
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(inj: &Injection, key: &str) -> Option<String> {
        inj.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn detects_supported_shells() {
        assert_eq!(shell_kind("zsh", ShellIntegration::Detect), Some(ShellIntegration::Zsh));
        assert_eq!(shell_kind("fish", ShellIntegration::Detect), Some(ShellIntegration::Fish));
        assert_eq!(shell_kind("nu", ShellIntegration::Detect), Some(ShellIntegration::Nushell));
        assert_eq!(shell_kind("elvish", ShellIntegration::Detect), Some(ShellIntegration::Elvish));
        assert_eq!(shell_kind("xonsh", ShellIntegration::Detect), None);
        assert_eq!(shell_kind("zsh", ShellIntegration::None), None);
        assert_eq!(shell_kind("sh", ShellIntegration::Bash), Some(ShellIntegration::Bash));
    }

    #[test]
    fn injections_per_shell() {
        let dir = Path::new("/c/litty");
        let zsh = injection(ShellIntegration::Zsh, dir, "", |k| (k == "ZDOTDIR").then(|| "/home/u/.config/zsh".into()));
        assert_eq!(env_of(&zsh, "ZDOTDIR").as_deref(), Some("/c/litty/zsh"));
        assert_eq!(env_of(&zsh, "LITTY_ZDOTDIR").as_deref(), Some("/home/u/.config/zsh"));
        assert_eq!(zsh.argv, None);

        let bash = injection(ShellIntegration::Bash, dir, "", |_| None);
        let argv = vec!["bash".to_string(), "--rcfile".to_string(), "/c/litty/bash/litty.bash".to_string()];
        assert_eq!(bash.argv, Some(argv));
        assert_eq!(env_of(&bash, "LITTY_BASH_INJECT").as_deref(), Some("1"));

        let fish = injection(ShellIntegration::Fish, dir, "", |_| None);
        assert_eq!(env_of(&fish, "XDG_DATA_DIRS").as_deref(), Some("/c/litty/data:/usr/local/share:/usr/share"));
        assert_eq!(env_of(&fish, "LITTY_SHELL_INTEGRATION_XDG_DIR").as_deref(), Some("/c/litty/data"));

        let nu = injection(ShellIntegration::Nushell, dir, "", |k| (k == "XDG_DATA_DIRS").then(|| "/opt/share".into()));
        assert_eq!(env_of(&nu, "XDG_DATA_DIRS").as_deref(), Some("/c/litty/data:/opt/share"));
        assert_eq!(nu.argv, None);
    }

    /// Only a script that takes the token out of the environment is given one.
    #[test]
    fn the_token_goes_to_the_shells_that_take_it_away() {
        use ShellIntegration::{Bash, Elvish, Fish, Nushell, Zsh};
        for (kind, script) in [(Zsh, Some(ZSHENV)), (Bash, Some(BASH)), (Fish, Some(FISH)), (Nushell, Some(NU)), (Elvish, None)] {
            let given = env_of(&injection(kind, Path::new("/c"), "t0k", |_| None), TOKEN_ENV);
            assert_eq!(given.as_deref(), script.map(|_| "t0k"), "{kind:?}");
            assert!(script.is_none_or(|script| script.contains(TOKEN_ENV)), "{kind:?}");
            assert_eq!(env_of(&injection(kind, Path::new("/c"), "", |_| None), TOKEN_ENV), None, "{kind:?}");
        }
    }

    #[test]
    fn writes_scripts_atomically_and_idempotently() {
        let dir = std::env::temp_dir().join(format!("litty-si-test-{}", std::process::id()));
        write_scripts(&dir).unwrap();
        write_scripts(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("zsh/.zshenv")).unwrap(), ZSHENV);
        assert!(dir.join("data/fish/vendor_conf.d/litty-integration.fish").exists());
        assert!(dir.join("data/nushell/vendor/autoload/litty.nu").exists());
        assert!(dir.join("data/elvish/lib/litty.elv").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two processes first-running a new version write the same scripts at once.
    /// Every call must succeed: a failure is cached for the process lifetime and
    /// disables shell integration. Two threads model the two processes.
    #[test]
    fn concurrent_write_scripts_never_fails() {
        let root = std::env::temp_dir().join(format!("litty-si-race-{}", std::process::id()));
        let mut failures = Vec::new();
        for round in 0..100 {
            let dir = root.join(round.to_string());
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let (dir, barrier) = (dir.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        write_scripts(&dir)
                    })
                })
                .collect();
            for h in handles {
                if let Err(e) = h.join().unwrap() {
                    failures.push(format!("round {round}: {e}"));
                }
            }
            assert_eq!(std::fs::read_to_string(dir.join("bash/litty.bash")).unwrap(), BASH, "round {round}: corrupt final script");
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(failures.is_empty(), "{} writer failures, e.g. {:?}", failures.len(), &failures[..failures.len().min(3)]);
    }

    /// A cache with script folders of these names; removed by the caller.
    fn cache_with(test: &str, versions: &[&str]) -> PathBuf {
        let cache = std::env::temp_dir().join(format!("litty-si-old-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        for version in versions {
            write_scripts(&cache.join("shell-integration").join(version)).unwrap();
        }
        cache
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_scripts_of_older_versions_are_removed() {
        let all = ["0.14.0", "0.16.10", "0.16.2", "0.16.3", "0.9.12", "00.1.2", "0.1", "0.1.2.3", "own"];
        let cache = cache_with("versions", &all);
        remove_old_scripts(&cache, "0.16.3", || Some(false));
        let left = names_in(&cache.join("shell-integration"));
        let _ = std::fs::remove_dir_all(&cache);
        assert_eq!(left, ["0.1", "0.1.2.3", "0.16.10", "0.16.3", "00.1.2", "own"]);
    }

    #[test]
    fn old_scripts_stay_while_another_litty_may_run() {
        let cache = cache_with("running", &["0.14.0"]);
        for answer in [Some(true), None] {
            remove_old_scripts(&cache, "0.16.3", || answer);
            assert_eq!(names_in(&cache.join("shell-integration")), ["0.14.0"], "{answer:?}");
        }
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn old_scripts_are_never_removed_through_a_symlink() {
        use std::os::unix::fs::symlink;
        let target = cache_with("target", &["0.14.0"]);
        let real = target.join("shell-integration/0.14.0");
        // A version, the folder of all versions, and Litty's cache as links.
        let version = cache_with("link", &["0.16.3"]);
        symlink(&real, version.join("shell-integration/0.14.0")).unwrap();
        let folder = cache_with("folder", &[]);
        std::fs::create_dir_all(&folder).unwrap();
        symlink(target.join("shell-integration"), folder.join("shell-integration")).unwrap();
        let whole = cache_with("whole", &[]);
        symlink(&target, &whole).unwrap();
        // And one inside a folder that goes.
        let inside = cache_with("inside", &["0.14.0"]);
        symlink(&real, inside.join("shell-integration/0.14.0/link")).unwrap();
        for cache in [&version, &folder, &whole, &inside] {
            remove_old_scripts(cache, "0.16.3", || Some(false));
            assert!(real.join("bash/litty.bash").exists(), "{}", cache.display());
        }
        assert!(!inside.join("shell-integration/0.14.0").exists());
        std::fs::remove_file(&whole).unwrap();
        for cache in [target, version, folder, inside] {
            let _ = std::fs::remove_dir_all(cache);
        }
    }

    /// The process list names this one, so another Litty would be seen too.
    #[test]
    fn a_running_process_is_found_by_its_name() {
        let own = libc::pid_t::try_from(std::process::id()).unwrap();
        assert!(process_ids().unwrap().contains(&own));
        let mut child = std::process::Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        let (listed, name) = (process_ids().unwrap().contains(&pid), process_name(pid));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(listed);
        assert_eq!(name.as_deref(), Some(&b"sleep"[..]));
    }

    #[test]
    fn a_litty_is_known_by_each_name_it_is_released_under() {
        for name in ["litty", "litty-macos-aarch64", "litty-macos-aar", "litty-linux-x86_64", "litty-linux-x86"] {
            assert!(is_litty_name(name.as_bytes()), "{name}");
        }
        for name in ["", "litt", "litty-integration", "kitty", "my-litty-macos-aarch64"] {
            assert!(!is_litty_name(name.as_bytes()), "{name}");
        }
    }

    #[test]
    fn write_scripts_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("litty-si-tmp-{}", std::process::id()));
        write_scripts(&dir).unwrap();
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    assert!(p.extension().is_none_or(|e| e != "tmp"), "leftover temp file {}", p.display());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

