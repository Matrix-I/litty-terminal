//! Background and interactive auto-update checks for Litty Terminal.
//!
//! Checks GitHub Releases for new versions, downloads release assets,
//! verifies SHA-256 checksums against `SHA256SUMS.txt`, and replaces
//! the running binary or `.app` bundle safely.

mod client;
mod install;
mod verify;

pub use client::fetch_latest_release;
pub use install::apply_update;
pub(crate) use install::download_and_verify_in;
use crate::cli::{out, outln};
use install::{install_download, install_release, platform_asset_candidates, prefetch_release, self_update_blocker, SelfUpdateBlocker, UpdateLock};

// Exercised by the integration-style checks in `security_poc`.
#[cfg(test)]
pub(crate) use client::parse_release_json;
#[cfg(test)]
pub(crate) use install::stage_binary;
#[cfg(test)]
pub use verify::sha256_digest;
#[cfg(test)]
pub(crate) use verify::verify_signature;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Update checking mode (Ghostty-compatible `auto-update` configuration).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum AutoUpdateMode {
    /// Periodically check in background and notify when an update is available.
    #[default]
    Check,
    /// Download and verify the update in background, then notify that it is ready.
    /// Installing still waits for the user (Check for Updates… or `litty +update`).
    Download,
    /// Do not check for updates automatically.
    Off,
}

/// Channel to track for updates.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum AutoUpdateChannel {
    #[default]
    Stable,
    Tip,
}

/// Parsed semantic version `major.minor.patch`, with `-prerelease` if it has one.
/// The derived order is the one of semver: `rc.2` < `rc.10` < the release.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub stage: Stage,
}

/// The variants are in semver order, as are those of `Identifier`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Prerelease(Vec<Identifier>),
    Release,
}

/// A part of a prerelease suffix between dots.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Identifier {
    Number(u64),
    Text(String),
}

impl Identifier {
    fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            None
        } else if s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse().ok().map(Self::Number)
        } else {
            Some(Self::Text(s.to_owned()))
        }
    }
}

impl std::fmt::Display for Identifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(number) => number.fmt(f),
            Self::Text(text) => text.fmt(f),
        }
    }
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let trimmed = s.trim().trim_start_matches(['v', 'V']);
        let (core, stage) = match trimmed.split_once('-') {
            Some((core, suffix)) => (core, Stage::Prerelease(suffix.split('.').map(Identifier::parse).collect::<Option<_>>()?)),
            None => (trimmed, Stage::Release),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        Some(Self { major, minor, patch, stage })
    }

    pub fn is_prerelease(&self) -> bool {
        self.stage != Stage::Release
    }

    /// The version of this build. The package version of a release candidate is
    /// the one of the release it leads to, so its build also gets the tag.
    pub fn current() -> Self {
        Self::of_build(env!("CARGO_PKG_VERSION"), option_env!("LITTY_RELEASE_TAG"))
    }

    /// A `tag` of another version than `package` is not the one of this build.
    fn of_build(package: &str, tag: Option<&str>) -> Self {
        let package = Self::parse(package).unwrap_or(Self { major: 0, minor: 0, patch: 0, stage: Stage::Release });
        tag.and_then(Self::parse)
            .filter(|tag| (tag.major, tag.minor, tag.patch) == (package.major, package.minor, package.patch))
            .unwrap_or(package)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Stage::Prerelease(suffix) = &self.stage {
            for (i, identifier) in suffix.iter().enumerate() {
                write!(f, "{}{identifier}", if i == 0 { '-' } else { '.' })?;
            }
        }
        Ok(())
    }
}

/// Release asset metadata.
#[derive(Clone, Debug)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
}

/// GitHub release information.
#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: Version,
    pub html_url: String,
    pub assets: Vec<ReleaseAsset>,
}

pub(crate) const SUMS_NAME: &str = "SHA256SUMS.txt";

/// Path to cache directory `~/.cache/litty`.
fn cache_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".cache").join("litty")
    } else {
        std::env::temp_dir().join("litty")
    }
}

/// Directory holding downloaded releases, one subdirectory per tag.
fn updates_dir() -> PathBuf {
    cache_dir().join("updates")
}

/// Path to timestamp file recording the last update check.
fn last_check_file() -> PathBuf {
    cache_dir().join("last_update_check")
}

/// Check if at least 24 hours have elapsed since the last background update check.
pub fn is_check_due() -> bool {
    let path = last_check_file();
    let Ok(content) = fs::read_to_string(&path) else {
        return true;
    };
    let Ok(ts) = content.trim().parse::<u64>() else {
        return true;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    // 24 hours = 86400 seconds
    now.saturating_sub(ts) >= 86400
}

/// Record current timestamp as the last update check time.
pub fn mark_checked() {
    let dir = cache_dir();
    let _ = fs::create_dir_all(&dir);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let _ = fs::write(last_check_file(), now.to_string());
}

/// System binary path resolution with fallback.
fn resolve_system_bin(name: &'static str) -> &'static str {
    match name {
        "curl" => if Path::new("/usr/bin/curl").exists() { "/usr/bin/curl" } else { "curl" },
        "codesign" => if Path::new("/usr/bin/codesign").exists() { "/usr/bin/codesign" } else { "codesign" },
        "touch" => if Path::new("/usr/bin/touch").exists() { "/usr/bin/touch" } else { "touch" },
        _ => name,
    }
}

/// How to install an update on this platform, for notifications.
fn install_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Choose Litty ▸ Check for Updates… to install."
    } else {
        "Run `litty +update` to install."
    }
}

/// The `auto-update = check` notification. A blocked install gets the
/// blocker's advice. If the blocker check failed the normal hint stays:
/// following it reports that error.
fn check_notification(version: &Version, blocker: Result<Option<SelfUpdateBlocker>, String>) -> String {
    let hint = match blocker {
        Ok(Some(blocker)) => blocker.hint(),
        Ok(None) | Err(_) => install_hint(),
    };
    format!("v{version} is available. {hint}")
}

/// What `litty +check-update` says about getting an available update; like
/// `check_notification`, a failed blocker check keeps the normal hint.
fn cli_install_advice(blocker: Result<Option<SelfUpdateBlocker>, String>) -> String {
    match blocker {
        Ok(Some(blocker)) => format!("This copy of Litty cannot update itself. {}", blocker.hint()),
        Ok(None) | Err(_) => "Run `litty +update` to automatically download and install this update.".into(),
    }
}

/// What `auto-update = download` does with an available update.
enum DownloadStep {
    /// Only announce it, like `check`: this Litty cannot replace itself (ISSUE-018).
    Notify(String),
    Prefetch,
}

fn download_step(version: &Version, blocker: Result<Option<SelfUpdateBlocker>, String>) -> Result<DownloadStep, String> {
    Ok(match blocker? {
        Some(blocker) => DownloadStep::Notify(format!("v{version} is available. {}", blocker.hint())),
        None => DownloadStep::Prefetch,
    })
}

/// What a button of the Update Available dialog does.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UpdateChoice {
    Install,
    ViewRelease,
    Cancel,
}

/// The Update Available dialog: its text and each button with its action.
pub struct UpdatePrompt {
    pub message: String,
    buttons: &'static [(&'static str, UpdateChoice)],
}

impl UpdatePrompt {
    /// Button labels in dialog order. Cancel is last: `alert_choice` on Linux
    /// answers with the last button when it cannot show a dialog.
    pub fn labels(&self) -> Vec<&'static str> {
        self.buttons.iter().map(|(label, _)| *label).collect()
    }

    /// The action of the button at `index`; an index without a button cancels.
    pub fn choice(&self, index: usize) -> UpdateChoice {
        self.buttons.get(index).map_or(UpdateChoice::Cancel, |(_, choice)| *choice)
    }
}

/// The Update Available dialog for this install.
pub fn update_prompt(version: &Version) -> UpdatePrompt {
    update_prompt_for(version, &Version::current(), self_update_blocker())
}

fn update_prompt_for(version: &Version, current: &Version, blocker: Result<Option<SelfUpdateBlocker>, String>) -> UpdatePrompt {
    let reason = match blocker {
        Ok(None) => {
            return UpdatePrompt {
                message: format!("Litty v{version} is available (you have v{current}).\n\nWould you like to download and install this update now?"),
                buttons: &[
                    ("Update Now", UpdateChoice::Install),
                    ("View Release", UpdateChoice::ViewRelease),
                    ("Cancel", UpdateChoice::Cancel),
                ],
            };
        }
        Ok(Some(blocker)) => format!(". {}", blocker.hint()),
        // The install would fail on the same error.
        Err(e) => format!(": {e}"),
    };
    UpdatePrompt {
        message: format!("Litty v{version} is available (you have v{current}).\n\nThis copy of Litty cannot update itself{reason}"),
        buttons: &[("View Release", UpdateChoice::ViewRelease), ("Cancel", UpdateChoice::Cancel)],
    }
}

static CHECKING: AtomicBool = AtomicBool::new(false);
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Trigger an interactive check for updates (e.g. from macOS menu or keybinding).
/// Runs the network check on a background thread and posts the result back to the main thread.
pub fn start_interactive_check(
    proxy: crate::platform::gui::EventProxy<crate::AppEvent>,
    channel: AutoUpdateChannel,
) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let res = fetch_latest_release(channel);
        CHECKING.store(false, Ordering::SeqCst);
        let _ = proxy.send_event(crate::AppEvent::UpdateCheckResult(res));
    });
}

/// Download, verify, and apply update on a background thread, posting the result back to the main thread.
/// Returns `false` (and does nothing) when an install is already running in this process.
/// The event loop ends it with `finish_install` on `UpdateInstallResult`.
pub fn start_install_update(
    release: ReleaseInfo,
    proxy: crate::platform::gui::EventProxy<crate::AppEvent>,
) -> bool {
    spawn_install(
        &INSTALLING,
        move || install_release(&release).map(|()| release.version),
        move |res| {
            let _ = proxy.send_event(crate::AppEvent::UpdateInstallResult(res));
        },
    )
}

/// Whether an install was started and its result is not handled yet.
pub fn install_running() -> bool {
    INSTALLING.load(Ordering::SeqCst)
}

/// Called when `UpdateInstallResult` arrives.
pub fn finish_install() {
    INSTALLING.store(false, Ordering::SeqCst);
}

/// Run `work` on its own thread and hand its result to `post`, unless
/// `running` is already claimed. It stays claimed: whoever handles the result
/// releases it, so nothing handled before that sees the install as over.
fn spawn_install<R>(
    running: &'static AtomicBool,
    work: impl FnOnce() -> R + Send + 'static,
    post: impl FnOnce(R) + Send + 'static,
) -> bool {
    if running.swap(true, Ordering::SeqCst) {
        return false;
    }
    std::thread::spawn(move || {
        post(work());
    });
    true
}

/// Startup check run in a background thread if `auto_update != Off`.
pub fn check_on_startup(mode: AutoUpdateMode, channel: AutoUpdateChannel) {
    if mode == AutoUpdateMode::Off || !is_check_due() {
        return;
    }

    std::thread::spawn(move || {
        let current = Version::current();
        let Ok(release) = fetch_latest_release(channel) else {
            return;
        };
        mark_checked();

        if release.version <= current {
            return;
        }

        match mode {
            AutoUpdateMode::Check => {
                crate::platform::process::show_notification(
                    "Litty Update Available",
                    &check_notification(&release.version, self_update_blocker()),
                );
            }
            AutoUpdateMode::Download => match download_step(&release.version, self_update_blocker()) {
                Ok(DownloadStep::Notify(text)) => {
                    crate::platform::process::show_notification("Litty Update Available", &text);
                }
                Ok(DownloadStep::Prefetch) => match prefetch_release(&release) {
                    Ok(()) => crate::platform::process::show_notification(
                        "Litty Update Ready",
                        &format!("v{} has been downloaded and verified. {}", release.version, install_hint()),
                    ),
                    Err(e) => eprintln!("litty: background update download failed: {e}"),
                },
                Err(e) => eprintln!("litty: background update download failed: {e}"),
            },
            AutoUpdateMode::Off => {}
        }
    });
}

/// The newest release of the channel in the config file, for the CLI commands.
fn fetch_for_cli(config: &crate::config::Config, fetch: impl FnOnce(AutoUpdateChannel) -> Result<ReleaseInfo, String>) -> Result<ReleaseInfo, String> {
    fetch(config.auto_update_channel)
}

/// CLI command `litty +check-update`.
pub fn cli_check_update() {
    let config = crate::config::Config::load();
    let current = Version::current();
    outln!("Litty Terminal — Update Check");
    outln!("Current version: v{current}");
    out!("Checking GitHub releases... ");
    match fetch_for_cli(&config, fetch_latest_release) {
        Ok(release) => {
            outln!("done.");
            outln!("Latest version:  v{}", release.version);
            if release.version > current {
                outln!("\n⚡ An update is available: v{current} -> v{}", release.version);
                outln!("Release URL: {}", release.html_url);
                outln!("\n{}", cli_install_advice(self_update_blocker()));
            } else {
                outln!("\n✓ You are running the latest version of Litty.");
            }
        }
        Err(e) => {
            outln!("failed.");
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

/// CLI command `litty +update` (supports `--force`).
pub fn cli_update(force: bool) {
    let config = crate::config::Config::load();
    let current = Version::current();
    outln!("Litty Terminal — Self-Updater");
    outln!("Current version: v{current}");
    out!("Checking for new releases... ");
    let release = match fetch_for_cli(&config, fetch_latest_release) {
        Ok(r) => {
            outln!("done (found v{}).", r.version);
            r
        }
        Err(e) => {
            outln!("failed.");
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    if release.version <= current && !force {
        outln!("✓ Litty is already up to date (v{current}).");
        outln!("(To reinstall anyway, run `litty +update --force`)");
        return;
    }

    match self_update_blocker() {
        Ok(None) => {}
        Ok(Some(blocker)) => {
            eprintln!("Error: {blocker}");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }

    let dir = updates_dir();
    let _lock = UpdateLock::acquire(&dir).unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        std::process::exit(1);
    });

    let downloaded = std::cell::Cell::new(false);
    let fetched = download_and_verify_in(&dir, &release, &platform_asset_candidates(), || {
        downloaded.set(true);
        outln!("Downloading the {}/{} build...", std::env::consts::OS, std::env::consts::ARCH);
    });
    let (dest_file, name) = match fetched {
        Ok(res) => {
            if !downloaded.get() {
                outln!("Using the v{} build downloaded earlier.", release.version);
            }
            outln!("✓ `{}` ready. SHA-256 checksum verified.", res.1);
            res
        }
        Err(e) => {
            eprintln!("Error downloading/verifying update: {e}");
            std::process::exit(1);
        }
    };

    out!("Installing update... ");
    match install_download(&dir, &release, || apply_update(&dest_file, &name)) {
        Ok(()) => {
            outln!("done!");
            outln!("\n🎉 Successfully updated Litty to v{}!", release.version);
            outln!("Please restart Litty to use the new version.");
        }
        Err(e) => {
            outln!("failed.");
            eprintln!("Error applying update: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
fn release(tag: &str, assets: &[&str]) -> ReleaseInfo {
    ReleaseInfo {
        tag_name: tag.to_string(),
        version: Version::parse(tag).unwrap(),
        html_url: format!("{}{tag}", client::WEB_TAG_PREFIX),
        assets: assets
            .iter()
            .map(|n| ReleaseAsset { name: n.to_string(), download_url: format!("https://invalid.invalid/{n}") })
            .collect(),
    }
}

#[cfg(test)]
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("litty-update-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_stays_running_until_its_result_is_handled() {
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(spawn_install(&RUNNING, || 7, move |res| tx.send((res, RUNNING.load(Ordering::SeqCst))).unwrap()));
        assert_eq!(rx.recv().unwrap(), (7, true), "posting the result must not end the install");
        assert!(!spawn_install(&RUNNING, || 8, |_| panic!("a second install must not start")));
    }

    /// The only test on `INSTALLING` itself, so nothing races it.
    #[test]
    fn handling_the_result_ends_the_install() {
        INSTALLING.store(true, Ordering::SeqCst);
        assert!(install_running());
        finish_install();
        assert!(!install_running());
    }

    #[test]
    fn blocked_background_download_only_announces() {
        let v = Version::parse("v9.9.9").unwrap();
        let blocker = install::SelfUpdateBlocker::NotWritable { target: "/usr/bin/litty".into(), dir: "/usr/bin".into() };
        match download_step(&v, Ok(Some(blocker))) {
            Ok(DownloadStep::Notify(text)) => assert_eq!(text, "v9.9.9 is available. Update it with your package manager."),
            _ => panic!("a blocked install must not prefetch"),
        }
        let dev = install::SelfUpdateBlocker::DevBuild("/src/target/release/litty".into());
        match download_step(&v, Ok(Some(dev))) {
            Ok(DownloadStep::Notify(text)) => assert_eq!(text, "v9.9.9 is available. Rebuild it from source."),
            _ => panic!("a dev build must not prefetch"),
        }
        assert!(matches!(download_step(&v, Ok(None)), Ok(DownloadStep::Prefetch)));
        assert!(matches!(download_step(&v, Err("x".into())), Err(e) if e == "x"));
    }

    fn homebrew() -> SelfUpdateBlocker {
        SelfUpdateBlocker::PackageManaged {
            target: "/opt/homebrew/Cellar/litty/1.0/bin/litty".into(),
            dir: "/opt/homebrew/Cellar/litty/1.0/bin".into(),
            manager: install::PackageManager::Homebrew,
        }
    }

    /// Both texts used to send a blocked install to an update that refuses.
    #[test]
    fn the_update_notification_gives_advice_that_works() {
        let v = Version::parse("9.9.9").unwrap();
        assert_eq!(
            check_notification(&v, Ok(Some(homebrew()))),
            "v9.9.9 is available. Update it with Homebrew (`brew upgrade litty`)."
        );
        let normal = format!("v9.9.9 is available. {}", install_hint());
        assert_eq!(check_notification(&v, Ok(None)), normal);
        assert_eq!(check_notification(&v, Err("x".into())), normal);
    }

    #[test]
    fn check_update_gives_advice_that_works() {
        assert_eq!(
            cli_install_advice(Ok(Some(homebrew()))),
            "This copy of Litty cannot update itself. Update it with Homebrew (`brew upgrade litty`)."
        );
        let normal = "Run `litty +update` to automatically download and install this update.";
        assert_eq!(cli_install_advice(Ok(None)), normal);
        assert_eq!(cli_install_advice(Err("x".into())), normal);
    }

    /// The dialog for v9.9.9 on v1.0.0, and what each of its buttons does.
    fn prompt(blocker: Result<Option<SelfUpdateBlocker>, String>) -> (String, Vec<(&'static str, UpdateChoice)>) {
        let prompt = update_prompt_for(&Version::parse("9.9.9").unwrap(), &Version::parse("1.0.0").unwrap(), blocker);
        let labels = prompt.labels();
        assert_eq!(prompt.choice(labels.len()), UpdateChoice::Cancel, "an unknown index must not act");
        let buttons = labels.into_iter().enumerate().map(|(i, label)| (label, prompt.choice(i))).collect();
        (prompt.message, buttons)
    }

    const NO_INSTALL: [(&str, UpdateChoice); 2] =
        [("View Release", UpdateChoice::ViewRelease), ("Cancel", UpdateChoice::Cancel)];

    #[test]
    fn the_update_dialog_offers_to_install_when_litty_can_update_itself() {
        let (message, buttons) = prompt(Ok(None));
        assert_eq!(
            message,
            "Litty v9.9.9 is available (you have v1.0.0).\n\nWould you like to download and install this update now?"
        );
        assert_eq!(
            buttons,
            [("Update Now", UpdateChoice::Install), ("View Release", UpdateChoice::ViewRelease), ("Cancel", UpdateChoice::Cancel)]
        );
    }

    #[test]
    fn the_update_dialog_of_a_blocked_install_says_why_and_cannot_install() {
        let blockers = [
            SelfUpdateBlocker::DevBuild("/src/target/release/litty".into()),
            SelfUpdateBlocker::NotWritable { target: "/opt/x/litty".into(), dir: "/opt/x".into() },
            SelfUpdateBlocker::PackageManaged {
                target: "/usr/bin/litty".into(),
                dir: "/usr/bin".into(),
                manager: install::PackageManager::System,
            },
        ];
        for blocker in blockers {
            let hint = blocker.hint();
            let (message, buttons) = prompt(Ok(Some(blocker)));
            assert_eq!(
                message,
                format!("Litty v9.9.9 is available (you have v1.0.0).\n\nThis copy of Litty cannot update itself. {hint}")
            );
            assert_eq!(buttons, NO_INSTALL);
        }
    }

    #[test]
    fn the_update_dialog_cannot_install_when_the_blocker_check_failed() {
        let (message, buttons) = prompt(Err("cannot determine current executable: x".into()));
        assert_eq!(
            message,
            "Litty v9.9.9 is available (you have v1.0.0).\n\nThis copy of Litty cannot update itself: cannot determine current executable: x"
        );
        assert_eq!(buttons, NO_INSTALL);
    }

    #[test]
    fn test_version_parse() {
        assert_eq!(Version::parse("v0.3.0"), Some(Version { major: 0, minor: 3, patch: 0, stage: Stage::Release }));
        assert_eq!(Version::parse("0.3.1"), Some(Version { major: 0, minor: 3, patch: 1, stage: Stage::Release }));
        assert_eq!(Version::parse("v1.0.0-rc1"), Some(Version { major: 1, minor: 0, patch: 0, stage: Stage::Prerelease(vec![Identifier::Text("rc1".into())]) }));
        assert!(Version::parse("invalid").is_none());
    }

    #[test]
    fn versions_are_in_semver_order() {
        // The order of semver.org, §11, and that of the candidates of a release.
        let ascending = [
            "v0.16.1", "v0.16.2-alpha", "v0.16.2-alpha.1", "v0.16.2-alpha.beta", "v0.16.2-beta", "v0.16.2-beta.2",
            "v0.16.2-beta.11", "v0.16.2-rc.1", "v0.16.2-rc.2", "v0.16.2-rc.10", "v0.16.2", "v0.16.3-rc.1", "v0.17.0-rc.1", "v0.17.0",
        ];
        let versions: Vec<_> = ascending.iter().map(|tag| Version::parse(tag).unwrap()).collect();
        for (i, a) in versions.iter().enumerate() {
            assert_eq!(format!("v{a}"), ascending[i]);
            for (j, b) in versions.iter().enumerate() {
                assert_eq!(a.cmp(b), i.cmp(&j), "{a} and {b}");
            }
        }
        for bad in ["v1.2.3-", "v1.2.3-rc.", "v1.2.3-rc..1", "v1.2.3-rc_1", "v1.2.3-rc.1+x", "v1.2.3-rc.99999999999999999999"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_candidate_knows_its_tag() {
        let version = |tag| Version::of_build("0.16.2", tag).to_string();
        assert_eq!(version(Some("v0.16.2-rc.1")), "0.16.2-rc.1");
        assert_eq!(version(Some("v0.16.2")), "0.16.2");
        for other in [None, Some(""), Some("main"), Some("v0.16.3-rc.1"), Some("v0.17.2")] {
            assert_eq!(version(other), "0.16.2", "{other:?}");
        }
    }

    #[test]
    fn the_command_line_follows_the_channel_of_the_config() {
        for (text, channel) in [("", AutoUpdateChannel::Stable), ("auto-update-channel = tip", AutoUpdateChannel::Tip)] {
            let (config, _) = crate::config::Config::parse(text);
            let mut asked = None;
            let _ = fetch_for_cli(&config, |channel| {
                asked = Some(channel);
                Err("offline".into())
            });
            assert_eq!(asked, Some(channel), "{text:?}");
        }
    }

    #[test]
    fn test_version_comparison() {
        let v030 = Version { major: 0, minor: 3, patch: 0, stage: Stage::Release };
        let v031 = Version { major: 0, minor: 3, patch: 1, stage: Stage::Release };
        let v100 = Version { major: 1, minor: 0, patch: 0, stage: Stage::Release };
        assert!(v031 > v030);
        assert!(v100 > v031);
        assert_eq!(v030, Version { major: 0, minor: 3, patch: 0, stage: Stage::Release });
    }
}
