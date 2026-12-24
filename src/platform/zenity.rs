//! What `zenity` is handed, and what is said without it. Only the Linux
//! backend uses this; it sits outside `linux/` so its tests run on macOS too.

use std::ffi::CStr;

/// How many alerts `first_report` remembers.
const MAX_REPORTED: usize = 32;

/// `args` as zenity can take them under the locale `locale`, where `""` is the
/// one the environment names. Without a UTF-8 locale zenity refuses to start
/// when an argument is not ASCII, so such characters are spelled out or become
/// `?`. Starting it under `C.UTF-8` instead would fail where that locale is
/// missing, and no dialog would open.
pub(crate) fn args_for_locale(args: Vec<String>, locale: &CStr) -> Vec<String> {
    if args.iter().all(|arg| arg.is_ascii()) || is_utf8(locale) {
        return args;
    }
    args.iter().map(|arg| arg.replace('\u{2026}', "...").chars().map(|c| if c.is_ascii() { c } else { '?' }).collect()).collect()
}

/// Whether `setlocale(LC_ALL, locale)`, as zenity calls it, gives a UTF-8
/// locale. A name that is set but not installed leaves it in the C locale.
/// Litty's own locale is left alone.
fn is_utf8(locale: &CStr) -> bool {
    // SAFETY: `locale` is NUL-terminated and the base is null. The new locale is
    // used by this thread only, and freed after the previous one is restored;
    // the codeset string is read before that.
    unsafe {
        let new = libc::newlocale(libc::LC_ALL_MASK, locale.as_ptr(), std::ptr::null_mut());
        if new.is_null() {
            return false;
        }
        let previous = libc::uselocale(new);
        let utf8 = CStr::from_ptr(libc::nl_langinfo(libc::CODESET)).to_bytes().eq_ignore_ascii_case(b"UTF-8");
        libc::uselocale(previous);
        libc::freelocale(new);
        utf8
    }
}

/// True the first time this title and body are seen among the last
/// `MAX_REPORTED` alerts in `seen`, which records them: a repeating alert is
/// shown once, a different message under the same title is not lost.
pub(crate) fn first_report(seen: &std::sync::Mutex<Vec<(String, String)>>, title: &str, body: &str) -> bool {
    // A poisoned lock only means another thread panicked mid-push; the list is still usable.
    let mut seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if seen.iter().any(|(t, b)| t == title && b == body) {
        return false;
    }
    if seen.len() == MAX_REPORTED {
        seen.remove(0);
    }
    seen.push((title.to_string(), body.to_string()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Vec<String> {
        ["--text", "Updating… “Việt” a\nb"].map(String::from).to_vec()
    }

    #[test]
    fn a_locale_without_utf8_gets_ascii_only_arguments() {
        for locale in [c"C", c"POSIX", c"xx_XX.missing"] {
            assert_eq!(args_for_locale(args(), locale), ["--text", "Updating... ?Vi?t? a\nb"], "{locale:?}");
        }
    }

    #[test]
    fn a_utf8_locale_gets_the_arguments_unchanged() {
        // A Linux machine may have no `en_US.UTF-8`; glibc always has `C.UTF-8`.
        let locale = if cfg!(target_os = "linux") { c"C.UTF-8" } else { c"en_US.UTF-8" };
        assert_eq!(args_for_locale(args(), locale), args());
    }

    /// Child of `the_environments_locale_decides`: runs with `LC_ALL=C`.
    #[test]
    #[ignore = "run in a child process by the_environments_locale_decides"]
    fn environment_locale_child() {
        assert_eq!(std::env::var("LC_ALL").as_deref(), Ok("C"), "the variable must be inherited");
        assert_eq!(args_for_locale(vec!["a…".into()], c""), ["a..."]);
    }

    #[test]
    fn the_environments_locale_decides() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "platform::zenity::tests::environment_locale_child", "--ignored", "--test-threads=1"])
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}");
    }

    #[test]
    fn a_different_message_under_the_same_title_is_reported() {
        let seen = std::sync::Mutex::new(Vec::new());
        let title = "History operation failed";
        assert!(first_report(&seen, title, "History is busy."));
        assert!(!first_report(&seen, title, "History is busy."));
        assert!(first_report(&seen, title, "The history worker is unavailable."));
        assert!(first_report(&seen, "Update Check Failed", "History is busy."));
    }

    #[test]
    fn the_reported_alerts_are_bounded() {
        let seen = std::sync::Mutex::new(Vec::new());
        for i in 0..1000 {
            assert!(first_report(&seen, "Update Failed", &i.to_string()));
        }
        assert_eq!(seen.lock().unwrap().len(), MAX_REPORTED);
        assert!(!first_report(&seen, "Update Failed", "999"), "the newest are kept");
    }
}
