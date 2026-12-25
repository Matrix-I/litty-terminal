//! Skips of the real-shell tests, shared by `app::ai_bridge` and
//! `tests/yo_shells.rs`, which includes this file.

use std::ffi::OsStr;

/// Skip a test for want of `shell`, unless `require`
/// (`LITTY_REQUIRE_SHELLS`, names separated by spaces, set by CI) lists it.
fn shell_skip(require: Option<&OsStr>, shell: &str) {
    let required = require.is_some_and(|list| list.to_string_lossy().split_whitespace().any(|name| name == shell));
    assert!(!required, "LITTY_REQUIRE_SHELLS lists {shell}, but it is not installed");
    eprintln!("{shell}: skipped (not installed)");
}

/// `found`, the program of `shell`; `None` when it is not installed, which
/// fails the test where `LITTY_REQUIRE_SHELLS` lists the shell.
pub(crate) fn or_skip<T>(shell: &str, found: Option<T>) -> Option<T> {
    if found.is_none() {
        shell_skip(std::env::var_os("LITTY_REQUIRE_SHELLS").as_deref(), shell);
    }
    found
}

#[test]
fn a_missing_shell_is_skipped_unless_listed() {
    for require in [None, Some(""), Some("zsh bash"), Some("fishy nu-plugin")] {
        shell_skip(require.map(OsStr::new), "fish");
    }
}

#[test]
#[should_panic(expected = "LITTY_REQUIRE_SHELLS lists fish, but it is not installed")]
fn a_missing_listed_shell_fails() {
    shell_skip(Some(OsStr::new("zsh  fish nu")), "fish");
}
