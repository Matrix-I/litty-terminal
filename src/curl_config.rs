//! Shared curl helpers: config escaping and failure text.

/// Quote `s` as a curl config string: `\\`, `"`, `\n` and `\r` are escaped.
pub(crate) fn quote(s: &str) -> String {
    let extra = s.bytes().filter(|b| matches!(b, b'\\' | b'"' | b'\n' | b'\r')).count();
    let mut out = String::with_capacity(s.len() + extra + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Longest curl error line shown to the user.
const MAX_REASON: usize = 300;

/// Readable reason for a failed curl run: curl's own `--show-error` line
/// (`curl: (N) ...`, shown without `curl: `), else the last non-empty stderr
/// line (a `Warning:` may come first), else the exit status
/// (`curl exit status: 7`, `curl signal: 9 (SIGKILL)`).
pub(crate) fn failure_reason(status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = match lines.clone().find(|l| l.starts_with("curl: (")) {
        Some(error) => error.strip_prefix("curl: ").unwrap_or(error),
        None => match lines.next_back() {
            Some(last) => last,
            None => return format!("curl {status}"),
        },
    };
    let mut end = line.len().min(MAX_REASON);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::{failure_reason, quote};
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn failure_reason_uses_curls_error_line() {
        let status = ExitStatus::from_raw(7 << 8);
        let stderr = b"Warning: <stdin>:3: warning: 'x' uses unquoted whitespace\ncurl: (7) Failed to connect to h port 9 after 0 ms: Could not connect to server\n";
        assert_eq!(failure_reason(status, stderr), "(7) Failed to connect to h port 9 after 0 ms: Could not connect to server");
        // No `curl: (` line: the last non-empty line is the most specific.
        assert_eq!(failure_reason(status, b"first\nlast\n\n"), "last");
    }

    #[test]
    fn failure_reason_falls_back_to_the_exit_status() {
        assert_eq!(failure_reason(ExitStatus::from_raw(7 << 8), b""), "curl exit status: 7");
        assert_eq!(failure_reason(ExitStatus::from_raw(7 << 8), b"  \n"), "curl exit status: 7");
        let killed = failure_reason(ExitStatus::from_raw(9), b"");
        assert!(killed.starts_with("curl signal: 9"), "{killed}");
        assert!(!killed.contains("Some("), "{killed}");
    }

    #[test]
    fn failure_reason_caps_a_long_line_at_a_char_boundary() {
        let line = format!("curl: (1) {}", "é".repeat(1000));
        let reason = failure_reason(ExitStatus::from_raw(1 << 8), line.as_bytes());
        assert!(reason.len() <= 300, "{}", reason.len());
        assert!(reason.starts_with("(1) é"), "{reason}");
    }

    #[test]
    fn curl_config_escapes() {
        assert_eq!(quote("a\"\\\nb"), "\"a\\\"\\\\\\nb\"");
    }

    #[test]
    fn curl_quote_matches_original_with_one_allocation() {
        for input in [String::new(), "x".repeat(500_000), "\\\"\n\rx".repeat(100_000), "@/tmp/secret\té😀".into()] {
            let expected = format!("\"{}\"", input.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r"));
            assert_eq!(crate::test_alloc::allocations(|| assert_eq!(quote(&input), expected)), 1);
        }
    }
}
