//! Choosing the platform build, caching verified downloads, and replacing the running binary.

use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;

use super::client::download_file;
#[cfg(target_os = "macos")]
use super::resolve_system_bin;
use super::updates_dir;
use super::verify::{expected_hash, signature_asset, verify_checksum, verify_signature};
use super::{ReleaseAsset, ReleaseInfo, SUMS_NAME};

/// Detect if current executable is running inside an `.app` bundle on macOS.
#[cfg(target_os = "macos")]
pub(super) fn find_macos_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut current = exe.parent()?;
    while let Some(parent) = current.parent() {
        if current.extension().is_some_and(|ext| ext == "app") {
            return Some(current.to_path_buf());
        }
        current = parent;
    }
    None
}

/// Release asset names for `os`/`arch` (`std::env::consts` naming), most specific first.
/// Releases up to v0.3.0 published unsuffixed names, built for one architecture only
/// (arm64 on macOS, x86_64 on Linux); they are offered only to that architecture.
pub(super) fn asset_candidates(os: &str, arch: &str, app_bundle: bool) -> Vec<String> {
    let (stem, ext, legacy_arch) = match (os, app_bundle) {
        ("macos", true) => ("Litty-macos", ".zip", "aarch64"),
        ("macos", false) => ("litty-macos", "", "aarch64"),
        _ => ("litty-linux", "", "x86_64"),
    };
    let mut names = vec![format!("{stem}-{arch}{ext}")];
    if arch == legacy_arch {
        names.push(format!("{stem}{ext}"));
    }
    names
}

/// Asset names appropriate for the current platform and installation.
pub(super) fn platform_asset_candidates() -> Vec<String> {
    #[cfg(target_os = "macos")]
    let app_bundle = find_macos_app_bundle().is_some();
    #[cfg(not(target_os = "macos"))]
    let app_bundle = false;
    asset_candidates(std::env::consts::OS, std::env::consts::ARCH, app_bundle)
}

/// First candidate the release both ships and lists in its checksum file.
pub(super) fn pick_asset<'a>(release: &'a ReleaseInfo, sums: &str, candidates: &[String]) -> Result<&'a ReleaseAsset, String> {
    let mut tags = sums.lines().filter_map(|line| line.strip_prefix("# litty-release: "));
    if tags.next() != Some(release.tag_name.as_str()) || tags.next().is_some() {
        return Err(format!("{SUMS_NAME} is not bound to release {}", release.tag_name));
    }
    candidates
        .iter()
        .find_map(|name| release.assets.iter().find(|a| &a.name == name && expected_hash(sums, name).is_some()))
        .ok_or_else(|| {
            format!(
                "release {} has no build for {}/{} (looked for {})",
                release.tag_name,
                std::env::consts::OS,
                std::env::consts::ARCH,
                candidates.join(", ")
            )
        })
}

pub(super) fn macho_arch(cpu_type: u32) -> Option<&'static str> {
    match cpu_type {
        0x0100_0007 => Some("x86_64"),
        0x0100_000c => Some("aarch64"),
        _ => None,
    }
}

pub(super) fn elf_arch(machine: u16) -> Option<&'static str> {
    match machine {
        62 => Some("x86_64"),
        183 => Some("aarch64"),
        _ => None,
    }
}

/// Architectures (`std::env::consts::ARCH` naming) an ELF, Mach-O or universal binary
/// header is built for. Empty when the header is not a recognised executable.
pub(super) fn binary_arches(h: &[u8]) -> Vec<&'static str> {
    let u16_at = |o: usize, be: bool| {
        h.get(o..o + 2).map(|b| if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) })
    };
    let u32_at = |o: usize, be: bool| {
        h.get(o..o + 4).map(|b| {
            let b = [b[0], b[1], b[2], b[3]];
            if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }
        })
    };
    match h.get(..4) {
        // ELF: e_machine at offset 18, in the byte order given by EI_DATA (2 = big endian).
        Some([0x7f, b'E', b'L', b'F']) => u16_at(18, h.get(5) == Some(&2)).and_then(elf_arch).into_iter().collect(),
        // 64-bit little-endian Mach-O: cputype follows the magic.
        Some([0xcf, 0xfa, 0xed, 0xfe]) => u32_at(4, false).and_then(macho_arch).into_iter().collect(),
        // Universal binary (big endian): nfat_arch, then fat_arch (20 B) or fat_arch_64 (32 B) entries.
        Some([0xca, 0xfe, 0xba, kind @ (0xbe | 0xbf)]) => {
            let stride = if *kind == 0xbe { 20 } else { 32 };
            let count = u32_at(4, true).unwrap_or(0).min(16) as usize;
            (0..count).filter_map(|i| u32_at(8 + i * stride, true)).filter_map(macho_arch).collect()
        }
        _ => Vec::new(),
    }
}

pub(super) fn ensure_binary_arch(header: &[u8], arch: &str) -> Result<(), String> {
    let found = binary_arches(header);
    if found.contains(&arch) {
        Ok(())
    } else if found.is_empty() {
        Err("downloaded update is not a recognised executable".to_string())
    } else {
        Err(format!("downloaded update is built for {}, but this machine is {arch}", found.join("/")))
    }
}

/// Refuse to install a binary that cannot run on this machine.
pub(super) fn check_binary_arch(path: &Path) -> Result<(), String> {
    let mut header = Vec::with_capacity(4096);
    fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut header))
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    ensure_binary_arch(&header, std::env::consts::ARCH)
}

/// Exclusive lock over the updates directory, shared by the app's threads and by
/// `litty +update` in another process (`flock` locks conflict across open files).
/// Released when dropped.
pub(super) struct UpdateLock(fs::File);

impl UpdateLock {
    pub(super) fn acquire(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".lock"))
            .map_err(|e| format!("cannot open update lock: {e}"))?;
        // SAFETY: flock on a file descriptor we own for the lifetime of `file`.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("another Litty update is already in progress".to_string());
        }
        Ok(Self(file))
    }
}

impl Drop for UpdateLock {
    /// Unlocks explicitly: closing the file is not enough while a child that
    /// another thread is starting still holds a copy of the descriptor.
    fn drop(&mut self) {
        // SAFETY: flock on a file descriptor we own. A failure needs no
        // handling: the file closes next, which releases the lock as well.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Download (or reuse) the release asset for `candidates` into `dir/<tag>/` and verify it.
/// Returns the verified file and its asset name. The caller holds the `UpdateLock`.
/// `on_download` runs once before the first network request; a verified cached copy skips it.
pub(crate) fn download_and_verify_in(
    dir: &Path,
    release: &ReleaseInfo,
    candidates: &[String],
    on_download: impl FnOnce(),
) -> Result<(PathBuf, String), String> {
    download_and_verify_with(dir, release, candidates, on_download, download_file, verify_signature)
}

fn download_and_verify_with(
    dir: &Path,
    release: &ReleaseInfo,
    candidates: &[String],
    on_download: impl FnOnce(),
    download: impl Fn(&str, &Path) -> Result<(), String>,
    verify: impl Fn(&Path, &Path) -> Result<(), String>,
) -> Result<(PathBuf, String), String> {
    let release_dir = dir.join(&release.tag_name);
    let sums_path = release_dir.join(SUMS_NAME);

    // Reuse a build that an earlier `auto-update = download` run already fetched,
    // but only together with a signature that still verifies.
    if let Ok(sums) = fs::read_to_string(&sums_path)
        && let Ok(asset) = pick_asset(release, &sums, candidates) {
            let path = release_dir.join(&asset.name);
            if path.is_file() && verify_checksum(&sums, &asset.name, &path).is_ok()
                && let Some(sig_asset) = signature_asset(release) {
                    let sig_path = release_dir.join(&sig_asset.name);
                    if sig_path.is_file() {
                        verify(&sums_path, &sig_path)?;
                        return Ok((path, asset.name.clone()));
                    }
                }
        }

    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == SUMS_NAME)
        .ok_or_else(|| format!("release {} does not contain {SUMS_NAME}", release.tag_name))?;
    // Unsigned releases are refused before anything is downloaded (fail closed).
    let sig_asset = signature_asset(release).ok_or_else(|| {
        format!("release {} is not signed (no {SUMS_NAME}.minisig / .sig / .asc); refusing to install it", release.tag_name)
    })?;
    on_download();
    fs::create_dir_all(&release_dir).map_err(|e| format!("cannot create {}: {e}", release_dir.display()))?;
    download(&sums_asset.download_url, &sums_path)?;
    let sums = fs::read_to_string(&sums_path).map_err(|e| format!("cannot read {SUMS_NAME}: {e}"))?;

    let sig_path = release_dir.join(&sig_asset.name);
    download(&sig_asset.download_url, &sig_path)?;
    if let Err(e) = verify(&sums_path, &sig_path) {
        let _ = fs::remove_file(&sums_path);
        let _ = fs::remove_file(&sig_path);
        return Err(e);
    }

    let asset = pick_asset(release, &sums, candidates)?;
    let path = release_dir.join(&asset.name);
    // Only a verified file ever carries the final name, so the reuse check above can trust it.
    let partial = release_dir.join(format!("{}.part", asset.name));
    download(&asset.download_url, &partial)
        .and_then(|()| verify_checksum(&sums, &asset.name, &partial))
        .and_then(|()| fs::rename(&partial, &path).map_err(|e| format!("cannot store verified download: {e}")))
        .map_err(|e| discard_temporary(&partial, e))?;
    Ok((path, asset.name.clone()))
}

/// Remove everything in the updates directory except the lock and the `keep` release.
pub(super) fn prune_other_releases(dir: &Path, keep: &str) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == keep || name == ".lock" {
            continue;
        }
        let path = entry.path();
        let _ = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
    }
}

/// Why this Litty cannot replace itself. Checked before anything is
/// downloaded, so a refused update leaves nothing behind (ISSUE-018).
#[derive(Debug, PartialEq)]
pub(super) enum SelfUpdateBlocker {
    /// Running from a `cargo` target directory.
    DevBuild(PathBuf),
    /// `dir` (where `target` is replaced) is not writable by this user.
    NotWritable { target: PathBuf, dir: PathBuf },
    /// `dir`, where `target` lives after resolving links, belongs to `manager`:
    /// replacing `target` would overwrite a file or link that `manager` owns.
    PackageManaged { target: PathBuf, dir: PathBuf, manager: PackageManager },
}

/// Who owns an install folder, decided by path alone (no package query).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PackageManager {
    /// dpkg, rpm and the like, which own `/usr` outside `/usr/local`.
    System,
    Homebrew,
    Nix,
    MacPorts,
}

impl PackageManager {
    /// The manager with a directory tree of its own that holds `dir`. `/usr`
    /// is not one: there a folder that is not writable is reported as such.
    fn with_own_tree(dir: &Path) -> Option<Self> {
        if dir.components().any(|c| c.as_os_str() == "Cellar" || c.as_os_str() == "Caskroom") {
            Some(Self::Homebrew)
        } else if dir.starts_with("/nix/store") {
            Some(Self::Nix)
        } else if cfg!(target_os = "macos") && (dir.starts_with("/opt/local") || dir.starts_with("/Applications/MacPorts")) {
            // MacPorts is macOS only; on Linux these are ordinary folders. It
            // puts app bundles in the second one.
            Some(Self::MacPorts)
        } else {
            None
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::System => "the system package manager",
            Self::Homebrew => "Homebrew",
            Self::Nix => "Nix",
            Self::MacPorts => "MacPorts",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::System => "Update it with your package manager.",
            Self::Homebrew => "Update it with Homebrew (`brew upgrade litty`).",
            Self::Nix => "Update it with Nix (for example `nix profile upgrade litty`).",
            Self::MacPorts => "Update it with MacPorts (`sudo port upgrade litty`).",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::System => {
                "It looks installed by a package manager; update it with that instead (for example `sudo apt upgrade litty` or `sudo dnf upgrade litty`)."
            }
            _ => self.hint(),
        }
    }
}

impl SelfUpdateBlocker {
    /// Short advice for a notification.
    pub(super) fn hint(&self) -> &'static str {
        match self {
            Self::DevBuild(_) => "Rebuild it from source.",
            Self::PackageManaged { manager, .. } => manager.hint(),
            Self::NotWritable { dir, .. } if system_package_dir(dir) => PackageManager::System.hint(),
            Self::NotWritable { .. } => "Its install folder is not writable; update it manually.",
        }
    }
}

impl std::fmt::Display for SelfUpdateBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DevBuild(exe) => write!(
                f,
                "Litty is running from a build target ({}).\nSelf-update is disabled for dev builds. Run `cargo build --release` instead.",
                exe.display()
            ),
            Self::NotWritable { target, dir } => {
                write!(f, "Litty at {} cannot update itself: {} is not writable by this user.", target.display(), dir.display())?;
                if system_package_dir(dir) {
                    write!(f, "\n{}", PackageManager::System.advice())?;
                }
                Ok(())
            }
            Self::PackageManaged { target, dir, manager } => write!(
                f,
                "Litty at {} will not update itself: {} belongs to {}.\n{}",
                target.display(),
                dir.display(),
                manager.name(),
                manager.advice()
            ),
        }
    }
}

/// `/usr` outside `/usr/local` belongs to the system package manager.
fn system_package_dir(dir: &Path) -> bool {
    dir.starts_with("/usr") && !dir.starts_with("/usr/local")
}

/// The blocker for the running executable, if any.
pub(super) fn self_update_blocker() -> Result<Option<SelfUpdateBlocker>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot determine current executable: {e}"))?;
    #[cfg(target_os = "macos")]
    let bundle = find_macos_app_bundle();
    #[cfg(not(target_os = "macos"))]
    let bundle: Option<PathBuf> = None;
    Ok(self_update_blocker_for(&exe, bundle.as_deref(), dir_writable, |p| fs::canonicalize(p)))
}

/// `bundle` is the `.app` that replaces as a whole (macOS); else `exe` is
/// replaced through `<exe>.new` + `rename` in its own directory. `resolve`
/// follows symlinks, for the package check only: the replacement works on the
/// unresolved path, so that is the one that must be writable.
fn self_update_blocker_for(
    exe: &Path,
    bundle: Option<&Path>,
    writable: impl Fn(&Path) -> bool,
    resolve: impl Fn(&Path) -> std::io::Result<PathBuf>,
) -> Option<SelfUpdateBlocker> {
    let exe_str = exe.to_string_lossy();
    if exe_str.contains("/target/debug/") || exe_str.contains("/target/release/") {
        return Some(SelfUpdateBlocker::DevBuild(exe.to_path_buf()));
    }
    let target = bundle.unwrap_or(exe);
    let dir = target.parent()?;
    // Homebrew's `bin/` and Nix profiles hold links into the package's tree. A
    // path that does not resolve is still checked as it is.
    let resolved = resolve(target).ok();
    for dir in [Some(dir), resolved.as_deref().and_then(Path::parent)].into_iter().flatten() {
        if let Some(manager) = PackageManager::with_own_tree(dir) {
            return Some(SelfUpdateBlocker::PackageManaged { target: target.into(), dir: dir.into(), manager });
        }
    }
    if !writable(dir) {
        Some(SelfUpdateBlocker::NotWritable { target: target.into(), dir: dir.into() })
    } else if system_package_dir(dir) {
        // Root can write here, but the file belongs to dpkg/rpm.
        Some(SelfUpdateBlocker::PackageManaged { target: target.into(), dir: dir.into(), manager: PackageManager::System })
    } else {
        None
    }
}

/// Whether this user may create and rename entries in `dir`, checked with the
/// effective uid/gid, as the later create and rename are.
fn dir_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the whole call.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

/// Download, verify and install `release`, then drop its cached download.
pub(super) fn install_release(release: &ReleaseInfo) -> Result<(), String> {
    install_release_in(&updates_dir(), release, self_update_blocker())
}

fn install_release_in(dir: &Path, release: &ReleaseInfo, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<(), String> {
    if let Some(blocker) = blocker? {
        return Err(blocker.to_string());
    }
    let _lock = UpdateLock::acquire(dir)?;
    let (file, name) = download_and_verify_in(dir, release, &platform_asset_candidates(), || {})?;
    install_download(dir, release, || apply_update(&file, &name))
}

/// Run `install` for the downloaded `release`, then remove the download, also
/// when it failed: nobody may try again. Downloads of other releases, which
/// interrupted updates leave, go as well. The caller holds the `UpdateLock`.
pub(super) fn install_download(dir: &Path, release: &ReleaseInfo, install: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let result = install();
    prune_other_releases(dir, &release.tag_name);
    let _ = fs::remove_dir_all(dir.join(&release.tag_name));
    result
}

/// Download and verify `release` without installing it (`auto-update = download`).
pub(super) fn prefetch_release(release: &ReleaseInfo) -> Result<(), String> {
    let dir = updates_dir();
    let _lock = UpdateLock::acquire(&dir)?;
    prune_other_releases(&dir, &release.tag_name);
    download_and_verify_in(&dir, release, &platform_asset_candidates(), || {}).map(drop)
}

/// Apply verified update to the current binary or macOS app bundle.
pub fn apply_update(downloaded_file: &Path, asset_name: &str) -> Result<(), String> {
    let current_exe = std::env::current_exe().map_err(|e| format!("cannot determine current executable: {e}"))?;

    if let Some(blocker) = self_update_blocker()? {
        return Err(blocker.to_string());
    }

    #[cfg(target_os = "macos")]
    if asset_name.ends_with(".zip") {
        let app_path = find_macos_app_bundle().ok_or("Litty is not running from an .app bundle")?;
        return apply_bundle(downloaded_file, &app_path);
    }

    #[cfg(not(target_os = "macos"))]
    let _ = asset_name;

    // Standalone binary replacement
    check_binary_arch(downloaded_file)?;
    replace_binary(downloaded_file, &current_exe, sign_binary)
}

/// `<exe>.new`, beside `exe` so the rename stays on one volume. The suffix is
/// appended: replacing an extension could name another file, or `exe` itself.
fn staging_path(exe: &Path) -> PathBuf {
    let mut path = exe.as_os_str().to_owned();
    path.push(".new");
    path.into()
}

/// Stages a copy of `downloaded_file` beside `exe`, signs it and renames it
/// over `exe`. A failure removes the staged copy and leaves `exe` as it was.
fn replace_binary(downloaded_file: &Path, exe: &Path, sign: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let staged = staging_path(exe);
    stage_binary(downloaded_file, &staged).map_err(|e| format!("cannot copy binary: {e}"))?;
    sign(&staged)
        .and_then(|()| fs::rename(&staged, exe).map_err(|e| format!("failed to replace binary {}: {e}", exe.display())))
        .map_err(|e| discard_temporary(&staged, e))
}

/// Removes a temporary file this update created, after `error` stopped it.
/// Returns `error`, followed by why the file is still there if it is.
fn discard_temporary(path: &Path, error: String) -> String {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            format!("{error} (also cannot remove {}: {e})", path.display())
        }
        _ => error,
    }
}

#[cfg(target_os = "macos")]
fn sign_binary(path: &Path) -> Result<(), String> {
    let status = Command::new(resolve_system_bin("codesign"))
        .args(["--force", "--deep", "--sign", "-"])
        .arg(path)
        .status()
        .map_err(|e| format!("failed to execute codesign on {path:?}: {e}"))?;
    if status.success() { Ok(()) } else { Err(format!("codesign failed on {path:?} ({status})")) }
}

#[cfg(not(target_os = "macos"))]
fn sign_binary(_: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn apply_bundle(downloaded_file: &Path, app_path: &Path) -> Result<(), String> {
    apply_bundle_with(downloaded_file, app_path, run_bundle_helper, crate::platform::exchange_directories)
}

#[cfg(target_os = "macos")]
fn apply_bundle_with(
    downloaded_file: &Path,
    app_path: &Path,
    mut run: impl FnMut(&mut Command) -> Result<(), String>,
    exchange: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), String> {
    // A sibling staging directory guarantees the exchange stays on one volume.
    let parent = app_path.parent().ok_or("app bundle has no parent directory")?;
    let staging_dir = create_bundle_staging(parent)?;

    struct StagingCleanup<'a>(&'a Path);
    impl Drop for StagingCleanup<'_> {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0);
        }
    }
    let _guard = StagingCleanup(&staging_dir);

    run(Command::new("/usr/bin/ditto")
        .args(["-xk"]).arg(downloaded_file).arg(&staging_dir))?;

    let staged_app = staging_dir.join("Litty.app");
    if !staged_app.exists() {
        return Err("extracted archive did not contain Litty.app".to_string());
    }
    let bin_path = staged_app.join("Contents").join("MacOS").join("litty");
    check_binary_arch(&bin_path)?;

    // Sign the staged tree before publishing it; the running bundle is untouched
    // until the single exchange below succeeds.
    run(Command::new(resolve_system_bin("codesign"))
        .args(["--force", "--deep", "--sign", "-"]).arg(&staged_app))?;
    run(Command::new(resolve_system_bin("touch")).arg(&staged_app))?;
    exchange(&staged_app, app_path)
        .map_err(|e| format!("cannot atomically replace app bundle: {e}"))?;
    Ok(())
}

/// Start of the name of a staging directory, before `<process id>-<number>`.
#[cfg(target_os = "macos")]
const STAGING_PREFIX: &str = ".litty-update-";

/// The process that made the staging directory called `name`, if it is one.
#[cfg(target_os = "macos")]
fn staging_owner(name: &str) -> Option<libc::pid_t> {
    let (pid, id) = name.strip_prefix(STAGING_PREFIX)?.split_once('-')?;
    let (pid, id) = (pid.parse::<libc::pid_t>().ok()?, id.parse::<u64>().ok()?);
    // `parse` also takes `+1` and `01`, which Litty does not write.
    (pid > 0 && format!("{STAGING_PREFIX}{pid}-{id}") == name).then_some(pid)
}

/// Remove the staging directories in `parent` that updates of this user left
/// when their process ended early, each up to a full copy of the app. One whose
/// process id is in use stays, whatever program has it now.
#[cfg(target_os = "macos")]
fn remove_stale_stagings(parent: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(staging_owner) else { continue };
        // SAFETY: signal 0 only asks whether the process exists; geteuid cannot fail.
        let (ended, user) = unsafe {
            (libc::kill(pid, 0) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH), libc::geteuid())
        };
        // `DirEntry::metadata` does not follow a symlink, nor does `remove_dir_all`.
        if ended && entry.metadata().is_ok_and(|meta| meta.is_dir() && meta.uid() == user) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(target_os = "macos")]
fn create_bundle_staging(parent: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    remove_stale_stagings(parent);
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..32 {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = parent.join(format!("{STAGING_PREFIX}{}-{id}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot stage update beside app bundle: {e}")),
        }
    }
    Err("cannot reserve an update staging directory".into())
}

#[cfg(target_os = "macos")]
fn run_bundle_helper(cmd: &mut Command) -> Result<(), String> {
    use std::time::{Duration, Instant};
    const HELPER_TIMEOUT: Duration = Duration::from_secs(60);
    let mut child = cmd.spawn().map_err(|e| format!("cannot start bundle helper: {e}"))?;
    let deadline = Instant::now() + HELPER_TIMEOUT;
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break if status.success() { Ok(()) } else { Err(format!("bundle helper failed: {status}")) },
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => break Err("bundle helper timed out".into()),
            Err(e) => break Err(format!("cannot wait for bundle helper: {e}")),
        }
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Copies `src` to a fresh executable file at `dest`. A stale or planted entry
/// at `dest` is unlinked (never followed) and the new file is created with
/// `O_EXCL | O_NOFOLLOW`, so the copy cannot write through a symlink (CWE-59).
/// A failed copy removes the file again.
pub(crate) fn stage_binary(src: &Path, dest: &Path) -> std::io::Result<()> {
    stage_with(src, dest, |input, output| std::io::copy(input, output).map(drop))
}

fn stage_with(src: &Path, dest: &Path, copy: impl FnOnce(&mut fs::File, &mut fs::File) -> std::io::Result<()>) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match fs::remove_file(dest) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut input = fs::File::open(src)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dest)?;
    // Only from here on is the file ours to remove.
    copy(&mut input, &mut output).map_err(|e| std::io::Error::new(e.kind(), discard_temporary(dest, e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::verify::sha256_digest;
    use crate::update::{release, temp_dir};

    /// `self_update_blocker_for` with symlink resolution failing, so a Litty
    /// installed on the test machine cannot change the answer.
    fn blocker_for(exe: &Path, bundle: Option<&Path>, writable: impl Fn(&Path) -> bool) -> Option<SelfUpdateBlocker> {
        self_update_blocker_for(exe, bundle, writable, |_| Err(std::io::ErrorKind::NotFound.into()))
    }

    #[test]
    fn self_update_blocker_names_the_reason() {
        let never = |_: &Path| -> bool { panic!("dev builds are refused before any access check") };
        assert_eq!(
            blocker_for(Path::new("/src/litty/target/release/litty"), None, never),
            Some(SelfUpdateBlocker::DevBuild("/src/litty/target/release/litty".into()))
        );

        let package = blocker_for(Path::new("/usr/bin/litty"), None, |_| false).unwrap();
        assert_eq!(package, SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() });
        let text = package.to_string();
        assert!(text.contains("/usr/bin is not writable") && text.contains("package manager") && text.contains("apt"), "{text}");
        assert_eq!(package.hint(), "Update it with your package manager.");

        let local = blocker_for(Path::new("/usr/local/bin/litty"), None, |_| false).unwrap();
        assert!(!local.to_string().contains("package manager"), "{local}");

        let checked = std::cell::RefCell::new(Vec::new());
        assert_eq!(blocker_for(Path::new("/home/u/.local/bin/litty"), None, |d| {
            checked.borrow_mut().push(d.to_path_buf());
            true
        }), None);
        assert_eq!(*checked.borrow(), [PathBuf::from("/home/u/.local/bin")]);

        let bundle = Path::new("/Applications/Litty.app");
        let blocked = blocker_for(&bundle.join("Contents/MacOS/litty"), Some(bundle), |d| d != Path::new("/Applications"));
        assert_eq!(blocked, Some(SelfUpdateBlocker::NotWritable { target: bundle.into(), dir: "/Applications".into() }));
    }

    #[test]
    fn a_writable_system_package_install_is_still_refused() {
        // Root can write /usr/bin, yet the file belongs to dpkg/rpm.
        let root = blocker_for(Path::new("/usr/bin/litty"), None, |_| true).unwrap();
        assert_eq!(root, SelfUpdateBlocker::PackageManaged { target: "/usr/bin/litty".into(), dir: "/usr/bin".into(), manager: PackageManager::System });
        let text = root.to_string();
        assert!(!text.contains("not writable"), "{text}");
        assert!(text.contains("/usr/bin") && text.contains("package manager") && text.contains("apt"), "{text}");
        assert_eq!(root.hint(), "Update it with your package manager.");

        assert_eq!(blocker_for(Path::new("/usr/local/bin/litty"), None, |_| true), None);
        assert_eq!(blocker_for(Path::new("/usr2/bin/litty"), None, |_| true), None);
    }

    #[test]
    fn package_manager_paths_are_refused_even_when_writable() {
        let mut cases = vec![
            ("/opt/homebrew/Cellar/litty/1.0/bin/litty", None, "brew upgrade litty"),
            ("/usr/local/Cellar/litty/1.0/bin/litty", None, "brew upgrade litty"),
            ("/home/linuxbrew/.linuxbrew/Cellar/litty/1.0/bin/litty", None, "brew upgrade litty"),
            (
                "/opt/homebrew/Caskroom/litty/1.0/Litty.app/Contents/MacOS/litty",
                Some("/opt/homebrew/Caskroom/litty/1.0/Litty.app"),
                "brew upgrade litty",
            ),
            ("/nix/store/abc-litty-1.0/bin/litty", None, "nix profile upgrade litty"),
        ];
        if cfg!(target_os = "macos") {
            cases.push(("/opt/local/bin/litty", None, "sudo port upgrade litty"));
            cases.push((
                "/Applications/MacPorts/Litty.app/Contents/MacOS/litty",
                Some("/Applications/MacPorts/Litty.app"),
                "sudo port upgrade litty",
            ));
        }
        for (exe, bundle, command) in cases {
            // A read-only `/nix/store` gets the same advice as a writable one.
            for writable in [true, false] {
                let blocker = blocker_for(Path::new(exe), bundle.map(Path::new), |_| writable);
                assert!(matches!(blocker, Some(SelfUpdateBlocker::PackageManaged { .. })), "{exe}: {blocker:?}");
                let blocker = blocker.unwrap();
                let text = blocker.to_string();
                assert!(text.contains(command), "{text}");
                assert!(!text.contains("apt") && !text.contains("dnf") && !text.contains("not writable"), "{text}");
                assert!(blocker.hint().contains(command), "{}", blocker.hint());
            }
        }
    }

    #[test]
    fn a_path_that_only_resembles_a_package_path_can_update() {
        for exe in [
            "/usr/local/bin/litty",
            "/opt/homebrew/bin/litty",
            "/Users/u/MyCellar/litty",
            "/Users/u/Caskroom2/litty",
            "/Users/u/nix/store/litty",
            "/nix/storeroom/litty",
            "/opt/localish/litty",
            // The file name itself is not a directory it lives in.
            "/Users/u/bin/Cellar",
        ] {
            assert_eq!(blocker_for(Path::new(exe), None, |_| true), None, "{exe}");
        }
        for bundle in [
            "/Applications/Litty.app",
            "/Applications/MacPortsX/Litty.app",
            "/Users/u/Applications/Litty.app",
        ] {
            let bundle = Path::new(bundle);
            assert_eq!(blocker_for(&bundle.join("Contents/MacOS/litty"), Some(bundle), |_| true), None, "{bundle:?}");
        }
    }

    #[test]
    fn a_link_into_a_package_directory_is_refused() {
        use std::os::unix::fs::symlink;
        let dir = temp_dir("package-link");
        let keg = dir.join("Cellar/litty/1.0/bin");
        let bin = dir.join("bin");
        fs::create_dir_all(&keg).unwrap();
        fs::create_dir(&bin).unwrap();
        fs::write(keg.join("litty"), "x").unwrap();
        let link = bin.join("litty");
        symlink("../Cellar/litty/1.0/bin/litty", &link).unwrap();

        let checked = std::cell::RefCell::new(Vec::new());
        let blocker = self_update_blocker_for(&link, None, |d| {
            checked.borrow_mut().push(d.to_path_buf());
            true
        }, |p| fs::canonicalize(p));
        let text = blocker.expect("a link into a Cellar is Homebrew's").to_string();
        assert!(text.contains(link.to_str().unwrap()) && text.contains("/Cellar/litty/1.0/bin belongs to Homebrew"), "{text}");

        // A link to an ordinary place stays allowed, and the writable check
        // looks at the link's own directory: that is where the file is replaced.
        checked.borrow_mut().clear();
        let plain = dir.join("plain");
        fs::create_dir(&plain).unwrap();
        fs::write(plain.join("litty"), "x").unwrap();
        fs::remove_file(&link).unwrap();
        symlink(plain.join("litty"), &link).unwrap();
        assert_eq!(self_update_blocker_for(&link, None, |d| {
            checked.borrow_mut().push(d.to_path_buf());
            true
        }, |p| fs::canonicalize(p)), None);
        assert_eq!(*checked.borrow(), [bin]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unresolvable_path_keeps_the_checks_on_the_path_itself() {
        let dir = temp_dir("package-dangling");
        let missing = dir.join("Cellar/litty/1.0/bin/litty");
        let blocker = self_update_blocker_for(&missing, None, |_| true, |p| fs::canonicalize(p));
        assert!(matches!(blocker, Some(SelfUpdateBlocker::PackageManaged { .. })), "{blocker:?}");
        let link = dir.join("litty");
        std::os::unix::fs::symlink(dir.join("gone"), &link).unwrap();
        assert_eq!(self_update_blocker_for(&link, None, |_| true, |p| fs::canonicalize(p)), None);
        assert_eq!(
            self_update_blocker_for(&link, None, |_| false, |p| fs::canonicalize(p)),
            Some(SelfUpdateBlocker::NotWritable { target: link.clone(), dir: dir.clone() })
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dir_writable_follows_the_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("writable");
        assert!(dir_writable(&dir));
        let locked = dir.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        // root bypasses permission bits, so the expectation follows the user.
        let locked_writable = dir_writable(&locked);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: geteuid has no preconditions.
        assert_eq!(locked_writable, unsafe { libc::geteuid() } == 0);
        assert!(!dir_writable(&dir.join("missing")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn blocked_install_downloads_nothing() {
        let dir = temp_dir("blocked-install");
        let updates = dir.join("updates");
        let r = release("v9.9.9", &["litty-linux-x86_64", SUMS_NAME, "SHA256SUMS.txt.minisig"]);
        let blocker = SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() };
        let error = install_release_in(&updates, &r, Ok(Some(blocker))).unwrap_err();
        assert!(error.contains("/usr/bin is not writable"), "{error}");
        assert!(!updates.exists(), "the refusal must come before the lock and the download");
        assert_eq!(install_release_in(&updates, &r, Err("cannot determine current executable: x".into())).unwrap_err(), "cannot determine current executable: x");
        assert!(!updates.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn bundle_install_stages_signs_and_exchanges_without_overlay() {
        let dir = temp_dir("bundle-install");
        let installed = dir.join("installed.app");
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("obsolete"), "old").unwrap();
        let source = dir.join("Litty.app");
        fs::create_dir_all(source.join("Contents/MacOS")).unwrap();
        // A freshly built arm64 binary, not a copy of /bin/echo: that is an
        // arm64e platform binary, and once re-signed ad hoc macOS 15 refuses
        // to run third-party arm64e code.
        let program = dir.join("echo.c");
        fs::write(&program, "#include <stdio.h>\nint main(int argc, char **argv) { return argc > 1 && puts(argv[1]) >= 0 ? 0 : 1; }\n").unwrap();
        assert!(Command::new("/usr/bin/cc").arg(&program).arg("-o").arg(source.join("Contents/MacOS/litty")).status().unwrap().success());
        fs::write(source.join("Contents/Info.plist"), "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>litty</string><key>CFBundleIdentifier</key><string>test.litty.update</string></dict></plist>").unwrap();
        let archive = dir.join("bundle.zip");
        run_bundle_helper(Command::new("/usr/bin/ditto").args(["-ck", "--keepParent"]).arg(&source).arg(&archive)).unwrap();
        for fail_at in 1..=3 {
            let mut call = 0;
            let result = apply_bundle_with(&archive, &installed, |command| {
                let current = call;
                call += 1;
                if current == fail_at { return Err("injected helper failure".into()); }
                if current == 0 { run_bundle_helper(command) } else { Ok(()) }
            }, |_, _| Err(std::io::Error::other("injected activation failure")));
            assert!(result.is_err());
            assert_eq!(fs::read(installed.join("obsolete")).unwrap(), b"old");
            assert!(!installed.join("Contents").exists());
            assert_eq!(fs::read_dir(&dir).unwrap().filter_map(Result::ok).filter(|entry| entry.file_name().to_string_lossy().starts_with(".litty-update-")).count(), 0);
        }
        assert!(apply_bundle(&archive, &dir.join("missing-parent/installed.app")).is_err());
        apply_bundle(&archive, &installed).unwrap();
        assert!(!installed.join("obsolete").exists());
        let output = Command::new(installed.join("Contents/MacOS/litty")).arg("updated bundle").output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"updated bundle\n");
        assert!(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(&installed).status().unwrap().success());
        fs::write(&archive, b"not a zip").unwrap();
        assert!(apply_bundle(&archive, &installed).is_err());
        assert!(installed.join("Contents/MacOS/litty").is_file());
        assert_eq!(fs::read_dir(&dir).unwrap().filter_map(Result::ok).filter(|entry| entry.file_name().to_string_lossy().starts_with(".litty-update-")).count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    /// The process id of a program that has ended.
    #[cfg(target_os = "macos")]
    fn ended_process() -> u32 {
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_new_update_removes_what_an_interrupted_one_left_beside_the_app() {
        let dir = temp_dir("stale-staging");
        let ended = ended_process();
        let stale = dir.join(format!(".litty-update-{ended}-0"));
        fs::create_dir_all(stale.join("Litty.app/Contents")).unwrap();
        fs::write(stale.join("Litty.app/Contents/Info.plist"), "copy").unwrap();

        let elsewhere = dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("file"), "keep").unwrap();
        let link = dir.join(format!(".litty-update-{ended}-1"));
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let file = dir.join(format!(".litty-update-{ended}-2"));
        fs::write(&file, "keep").unwrap();
        // launchd, which this user may not signal, and this process.
        let mut kept = vec![".litty-update-1-0".to_string(), format!(".litty-update-{}-4000000000", std::process::id())];
        // Names Litty does not give.
        kept.extend(["", "-", "-0x", "-+1", "-01", "-1-2", "-1.app"].map(|end| format!(".litty-update-{ended}{end}")));
        kept.extend([format!(".litty-update-0{ended}-1"), ".litty-update--1-1".into(), ".litty-update-0-1".into(), format!("litty-update-{ended}-1")]);
        for name in &kept {
            fs::create_dir(dir.join(name)).unwrap();
        }

        let staging = create_bundle_staging(&dir).unwrap();
        assert!(staging.is_dir());
        assert!(!stale.exists(), "the staging directory of a process that has ended");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(elsewhere.join("file")).unwrap(), b"keep");
        assert!(file.is_file());
        for name in &kept {
            assert!(dir.join(name).is_dir(), "{name}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_install_removes_its_download_also_when_it_fails() {
        for result in [Ok(()), Err("codesign failed".to_string())] {
            let dir = temp_dir("install-download");
            let release = release("v9.9.9", &["litty-test"]);
            for tag in ["v9.9.9", "v9.9.8"] {
                fs::create_dir(dir.join(tag)).unwrap();
                fs::write(dir.join(tag).join("litty-test"), "binary").unwrap();
            }
            let installed = install_download(&dir, &release, || {
                assert!(dir.join("v9.9.9/litty-test").is_file());
                result.clone()
            });
            assert_eq!(installed, result);
            assert!(!dir.join("v9.9.9").exists());
            assert!(!dir.join("v9.9.8").exists(), "an interrupted update of an older release");
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn fresh_and_cached_downloads_enforce_signed_release_tag() {
        use std::cell::Cell;
        for cached in [false, true] {
            for marker in ["# litty-release: v9.9.9\n", "", "# litty-release: v9.9.8\n", "# litty-release: v9.9.9\n# litty-release: v9.9.9\n"] {
                let dir = temp_dir("signed-tag-paths");
                let release = release("v9.9.9", &["litty-test", SUMS_NAME, "SHA256SUMS.txt.minisig"]);
                let release_dir = dir.join(&release.tag_name);
                fs::create_dir_all(&release_dir).unwrap();
                let sums = format!("{marker}{}  litty-test\n", sha256_digest(b"binary"));
                if cached {
                    fs::write(release_dir.join(SUMS_NAME), &sums).unwrap();
                    fs::write(release_dir.join("SHA256SUMS.txt.minisig"), "signature").unwrap();
                    fs::write(release_dir.join("litty-test"), "binary").unwrap();
                }
                let downloads = Cell::new(0);
                let verifications = Cell::new(0);
                let announced = Cell::new(0);
                let result = download_and_verify_with(&dir, &release, &["litty-test".into()], || announced.set(announced.get() + 1), |_, path| {
                    downloads.set(downloads.get() + 1);
                    let data = match path.file_name().unwrap().to_str().unwrap() {
                        SUMS_NAME => sums.as_bytes(),
                        "SHA256SUMS.txt.minisig" => b"signature",
                        "litty-test.part" => b"binary",
                        other => panic!("unexpected download {other}"),
                    };
                    fs::write(path, data).map_err(|e| e.to_string())
                }, |manifest, signature| {
                    // The verifier is an external process boundary. A successful
                    // signature must still be checked against the requested tag.
                    assert_eq!(fs::read_to_string(manifest).unwrap(), sums);
                    assert_eq!(fs::read(signature).unwrap(), b"signature");
                    verifications.set(verifications.get() + 1);
                    Ok(())
                });
                assert_eq!(result.is_ok(), marker == "# litty-release: v9.9.9\n");
                if let Ok((path, name)) = result {
                    assert_eq!(name, "litty-test");
                    assert_eq!(fs::read(path).unwrap(), b"binary");
                    assert_eq!(downloads.get(), if cached { 0 } else { 3 });
                    assert_eq!(announced.get(), if cached { 0 } else { 1 });
                }
                assert!(verifications.get() >= 1);
                fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    fn copy_fails_part_way(_: &mut fs::File, output: &mut fs::File) -> std::io::Result<()> {
        std::io::Write::write_all(output, b"HALF")?;
        Err(std::io::ErrorKind::StorageFull.into())
    }

    #[test]
    fn a_copy_that_fails_part_way_leaves_no_staged_file() {
        let dir = temp_dir("stage-partial");
        let (src, dest) = (dir.join("downloaded"), dir.join("litty.new"));
        fs::write(&src, b"NEW").unwrap();
        let error = stage_with(&src, &dest, copy_fails_part_way).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        assert!(!dest.exists(), "the partial copy was left behind");
        fs::remove_dir_all(dir).unwrap();
    }

    /// An installed binary and a downloaded one in a directory of their own.
    fn installation(name: &str, exe: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = temp_dir(name);
        let (downloaded, exe) = (dir.join("downloaded"), dir.join(exe));
        fs::write(&downloaded, b"NEW").unwrap();
        fs::write(&exe, b"OLD").unwrap();
        (dir, downloaded, exe)
    }

    #[test]
    fn a_failed_signature_leaves_no_staged_file() {
        let (dir, downloaded, exe) = installation("replace-sign", "litty");
        let error = replace_binary(&downloaded, &exe, |_| Err("codesign failed".into())).unwrap_err();
        assert_eq!(error, "codesign failed");
        assert_eq!(fs::read(&exe).unwrap(), b"OLD");
        assert!(!staging_path(&exe).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_rename_leaves_no_staged_file() {
        let (dir, downloaded, exe) = installation("replace-rename", "litty");
        // A file cannot be renamed over a directory.
        fs::remove_file(&exe).unwrap();
        fs::create_dir(&exe).unwrap();
        let error = replace_binary(&downloaded, &exe, |_| Ok(())).unwrap_err();
        assert!(error.starts_with("failed to replace binary "), "{error}");
        assert!(!staging_path(&exe).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_clean_up_is_reported_after_the_cause() {
        let (dir, downloaded, exe) = installation("replace-clean-up", "litty");
        let error = replace_binary(&downloaded, &exe, |staged| {
            // `remove_file` fails on a directory, for root as well.
            fs::remove_file(staged).unwrap();
            fs::create_dir(staged).unwrap();
            Err("codesign failed".into())
        })
        .unwrap_err();
        let expected = format!("codesign failed (also cannot remove {}: ", staging_path(&exe).display());
        assert!(error.starts_with(&expected), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staging_leaves_the_binary_and_its_neighbours_alone() {
        for name in ["litty.new", "litty.bin"] {
            let (dir, downloaded, exe) = installation("replace-neighbour", name);
            if name == "litty.bin" {
                fs::write(dir.join("litty.new"), b"NOT OURS").unwrap();
            }
            replace_binary(&downloaded, &exe, |_| {
                assert_eq!(fs::read(&exe).unwrap(), b"OLD");
                Ok(())
            })
            .unwrap();
            assert_eq!(fs::read(&exe).unwrap(), b"NEW");
            assert!(!staging_path(&exe).exists());
            if name == "litty.bin" {
                assert_eq!(fs::read(dir.join("litty.new")).unwrap(), b"NOT OURS");
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_download_that_fails_part_way_leaves_no_partial_file() {
        let dir = temp_dir("download-partial");
        let release = release("v9.9.9", &["litty-test", SUMS_NAME, "SHA256SUMS.txt.minisig"]);
        let sums = format!("# litty-release: v9.9.9\n{}  litty-test\n", sha256_digest(b"binary"));
        let error = download_and_verify_with(&dir, &release, &["litty-test".into()], || {}, |_, path| {
            let partial = path.extension().is_some_and(|e| e == "part");
            fs::write(path, if partial { "bin" } else { sums.as_str() }).map_err(|e| e.to_string())?;
            if partial { Err("download failed".into()) } else { Ok(()) }
        }, |_, _| Ok(()))
        .unwrap_err();
        assert_eq!(error, "download failed");
        assert!(!dir.join("v9.9.9/litty-test.part").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_asset_candidates_per_arch() {
        assert_eq!(asset_candidates("macos", "aarch64", true), ["Litty-macos-aarch64.zip", "Litty-macos.zip"]);
        assert_eq!(asset_candidates("macos", "x86_64", true), ["Litty-macos-x86_64.zip"]);
        assert_eq!(asset_candidates("macos", "aarch64", false), ["litty-macos-aarch64", "litty-macos"]);
        assert_eq!(asset_candidates("macos", "x86_64", false), ["litty-macos-x86_64"]);
        assert_eq!(asset_candidates("linux", "x86_64", false), ["litty-linux-x86_64", "litty-linux"]);
        assert_eq!(asset_candidates("linux", "aarch64", false), ["litty-linux-aarch64"]);
    }

    #[test]
    fn test_pick_asset_requires_listing_in_sums() {
        let hash = "a".repeat(64);
        let r = release("v0.4.0", &["litty-linux-x86_64", "litty-linux", SUMS_NAME]);
        let candidates = asset_candidates("linux", "x86_64", false);
        // Only the legacy name is checksummed, so it wins despite being second.
        let sums = format!("# litty-release: v0.4.0\n{hash}  litty-linux\n");
        assert_eq!(pick_asset(&r, &sums, &candidates).unwrap().name, "litty-linux");
        let sums = format!("# litty-release: v0.4.0\n{hash}  litty-linux-x86_64\n{hash} *litty-linux\n");
        assert_eq!(pick_asset(&r, &sums, &candidates).unwrap().name, "litty-linux-x86_64");
        let err = pick_asset(&r, &sums, &asset_candidates("linux", "aarch64", false)).unwrap_err();
        assert!(err.contains("litty-linux-aarch64"), "{err}");
    }

    #[test]
    fn manifest_is_bound_to_exact_release_tag() {
        let release = release("v9.9.9", &["litty-test", SUMS_NAME]);
        let candidates = ["litty-test".to_string()];
        let sums = format!("{}  litty-test\n", "a".repeat(64));
        for marker in ["", "# litty-release: v9.9.8\n", "# litty-release: v9.9.9\n# litty-release: v9.9.9\n"] {
            assert!(pick_asset(&release, &format!("{marker}{sums}"), &candidates).is_err(), "must reject missing, wrong or duplicate version: {marker:?}");
        }
        assert_eq!(pick_asset(&release, &format!("# litty-release: v9.9.9\n{sums}"), &candidates).unwrap().name, "litty-test");
    }

    #[test]
    fn test_binary_arches() {
        let mut elf = vec![0u8; 64];
        elf[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        elf[18..20].copy_from_slice(&62u16.to_le_bytes());
        assert_eq!(binary_arches(&elf), ["x86_64"]);
        elf[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(binary_arches(&elf), ["aarch64"]);

        let mut macho = vec![0xcf, 0xfa, 0xed, 0xfe];
        macho.extend_from_slice(&0x0100_000cu32.to_le_bytes());
        assert_eq!(binary_arches(&macho), ["aarch64"]);

        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        for cpu in [0x0100_0007u32, 0x0100_000c] {
            fat.extend_from_slice(&cpu.to_be_bytes());
            fat.extend_from_slice(&[0; 16]);
        }
        assert_eq!(binary_arches(&fat), ["x86_64", "aarch64"]);

        assert!(binary_arches(b"PK\x03\x04zip").is_empty());
        assert!(binary_arches(&[0x7f, b'E']).is_empty());
    }

    #[test]
    fn test_ensure_binary_arch() {
        let mut macho = vec![0xcf, 0xfa, 0xed, 0xfe];
        macho.extend_from_slice(&0x0100_000cu32.to_le_bytes());
        assert!(ensure_binary_arch(&macho, "aarch64").is_ok());
        let err = ensure_binary_arch(&macho, "x86_64").unwrap_err();
        assert!(err.contains("built for aarch64") && err.contains("x86_64"), "{err}");
        assert!(ensure_binary_arch(b"<html>", "x86_64").is_err());
    }

    #[test]
    fn test_update_lock_is_exclusive() {
        let dir = temp_dir("lock");
        let first = UpdateLock::acquire(&dir).unwrap();
        assert!(UpdateLock::acquire(&dir).is_err());
        drop(first);
        assert!(UpdateLock::acquire(&dir).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dropped_update_lock_is_free_while_a_copy_of_its_descriptor_is_open() {
        let dir = temp_dir("lock-copy");
        let lock = UpdateLock::acquire(&dir).unwrap();
        // Stands in for a child that another thread forked and that has not reached exec yet.
        let inherited = lock.0.try_clone().unwrap();
        assert!(UpdateLock::acquire(&dir).is_err());
        drop(lock);
        let again = UpdateLock::acquire(&dir);
        assert!(again.is_ok(), "{:?}", again.err());
        drop(inherited);
        assert!(UpdateLock::acquire(&dir).is_err(), "closing the old copy must not release the new lock");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_download_reuses_verified_cache_without_network() {
        let dir = temp_dir("cache");
        let r = release("v9.9.9", &["litty-test", SUMS_NAME]);
        let release_dir = dir.join(&r.tag_name);
        fs::create_dir_all(&release_dir).unwrap();
        fs::write(release_dir.join("litty-test"), b"binary").unwrap();
        fs::write(release_dir.join(SUMS_NAME), format!("{}  litty-test\n", sha256_digest(b"binary"))).unwrap();

        // Unsigned release in cache must be rejected (fail closed).
        assert!(download_and_verify_in(&dir, &r, &["litty-test".to_string()], || {}).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_other_releases_keeps_lock_and_current() {
        let dir = temp_dir("prune");
        for sub in ["v0.3.0", "v0.4.0", "staging"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        fs::write(dir.join(".lock"), b"").unwrap();
        fs::write(dir.join("litty-macos"), b"old layout").unwrap();
        prune_other_releases(&dir, "v0.4.0");
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, [".lock", "v0.4.0"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
