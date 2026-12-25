//! Control strings: DCS requests (XTGETTCAP, DECRQSS) and their replies,
//! OSC payload decoders, and the size limits for OSC / DCS / APC strings.

use super::*;
use crate::terminal::base64;

/// Longest OSC 0/2 title kept, in bytes; the Wayland title request has the
/// same limit (ISSUE-021, ISSUE-055).
pub(super) const MAX_TITLE_BYTES: usize = 2048;

/// The longest prefix of `s` of at most `max` bytes that ends on a char boundary.
pub(super) fn cut_at_char(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// Includes OSC 52 command/target fields in addition to its 1 MiB base64 payload.
pub(super) const MAX_OSC_BYTES: usize = (1 << 20) + 64;

/// A control string that got no bytes for this long is not coming to an end.
pub(super) const STRING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The bytes of a string between two looks at the clock: reading it for every
/// byte of an image would cost more than storing the byte.
pub(super) const STRING_CHECK_BYTES: usize = 64;

/// Whether the string that last got bytes at `since` has been silent too long.
/// If not, it has just got some, so `since` moves to now: a transfer that is
/// slow but live is never cut off.
pub(super) fn string_stalled(since: &mut Option<std::time::Instant>) -> bool {
    let Some(last) = since else { return false };
    let now = std::time::Instant::now();
    let stalled = now.duration_since(*last) > STRING_TIMEOUT;
    if !stalled {
        *last = now;
    }
    stalled
}

impl Grid {
    /// XTGETTCAP: answer one hex-encoded terminfo capability name.
    pub(super) fn reply_termcap(&mut self, hex_name: &[u8]) {
        if hex_name.is_empty() || !hex_name.len().is_multiple_of(2) || !hex_name.iter().all(|b| b.is_ascii_hexdigit()) {
            return;
        }
        let name = decode_hex(hex_name);
        let value = name.as_deref().and_then(termcap);
        match value {
            Some(v) => {
                let _ = write!(self.response, "\x1bP1+r{}", std::str::from_utf8(hex_name).unwrap_or(""));
                if !v.is_empty() {
                    self.response.push(b'=');
                    for b in v.bytes() {
                        let _ = write!(self.response, "{b:02X}");
                    }
                }
            }
            None => {
                let _ = write!(self.response, "\x1bP0+r{}", std::str::from_utf8(hex_name).unwrap_or(""));
            }
        }
        self.response.extend_from_slice(b"\x1b\\");
    }

    /// OSC 52 read: say that the clipboard is empty, whatever it holds. The
    /// target comes from the program and goes back to the PTY, where a shell may
    /// read it as typed text, so only its first valid character is echoed; with
    /// none, the field stays empty. More than one would not match in Neovim.
    pub(super) fn reply_empty_clipboard(&mut self, target: &[u8], st: &str) {
        self.response.extend_from_slice(b"\x1b]52;");
        self.response.extend(target.iter().find(|b| matches!(b, b'c' | b'p' | b'q' | b's' | b'0'..=b'7')));
        self.response.push(b';');
        self.response.extend_from_slice(st.as_bytes());
    }

    /// DECRQSS: report the current SGR, scroll region or cursor style.
    pub(super) fn reply_decrqss(&mut self, request: &[u8]) {
        let body = match request {
            b"m" => Some(format!("{}m", self.sgr_report())),
            b"r" => Some(format!("{};{}r", self.scroll_top + 1, self.scroll_bot + 1)),
            b" q" => Some(format!("{} q", self.modes.cursor_shape.max(1))),
            b"\"q" => Some("0\"q".to_string()),
            _ => None,
        };
        let _ = match body {
            Some(b) => write!(self.response, "\x1bP1$r{b}\x1b\\"),
            None => write!(self.response, "\x1bP0$r\x1b\\"),
        };
    }

    /// The pen as an SGR parameter list (`0;1;38;2;r;g;b`).
    pub(super) fn sgr_report(&self) -> String {
        use std::fmt::Write as _;
        let p = self.cur.pen;
        let mut out = String::from("0");
        for (bit, code) in [(ATTR_BOLD, 1), (ATTR_DIM, 2), (ATTR_ITALIC, 3), (ATTR_INVERSE, 7), (ATTR_HIDDEN, 8), (ATTR_STRIKE, 9)] {
            if p.attrs & bit != 0 {
                let _ = write!(out, ";{code}");
            }
        }
        if p.underline != 0 {
            let _ = write!(out, ";4:{}", p.underline);
        }
        for (color, base) in [(p.fg, 38), (p.bg, 48)] {
            if color != 0 {
                let _ = write!(out, ";{base};2;{};{};{}", color >> 24, (color >> 16) & 0xFF, (color >> 8) & 0xFF);
            }
        }
        out
    }
}

/// A DCS request Litty answers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum DcsRequest {
    XtGetTcap,
    Decrqss,
    /// Sixel image; `true` = background stays transparent (DCS P2 = 1).
    Sixel(bool),
}

/// Largest APC (Kitty graphics chunk) or sixel string accepted, in bytes.
pub(super) const MAX_IMAGE_STRING: usize = 64 << 20;

/// Decode an XTGETTCAP hex string (`544E` → `TN`).
pub(super) fn decode_hex(hex: &[u8]) -> Option<String> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = hex
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

/// Terminfo capabilities reported through XTGETTCAP; "" marks a boolean.
pub(super) fn termcap(name: &str) -> Option<&'static str> {
    Some(match name {
        "TN" | "name" => "xterm-256color",
        "Co" | "colors" => "256",
        "RGB" => "8",
        "Tc" | "Su" | "fullkbd" => "",
        "Smulx" => "\x1b[4:%p1%dm",
        "Setulc" => "\x1b[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm",
        "Ss" => "\x1b[%p1%d q",
        "Se" => "\x1b[2 q",
        "Ms" => "\x1b]52;%p1%s;%p2%s\x07",
        "Sync" => "\x1b[?2026%?%p1%{1}%-%tl%eh%;",
        "smxx" => "\x1b[9m",
        "rmxx" => "\x1b[29m",
        "BE" => "\x1b[?2004h",
        "BD" => "\x1b[?2004l",
        "fe" => "\x1b[?1004h",
        "fd" => "\x1b[?1004l",
        _ => return None,
    })
}

/// OSC parameters joined back with `;` (vte splits on it), as lossy UTF-8 without
/// control characters, cut to at most `max` characters.
pub(super) fn lossy_join(parts: &[&[u8]], max: usize) -> String {
    let joined = parts.join(&b';');
    String::from_utf8_lossy(&joined).chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The host and the still percent-encoded path of `file://host/path`.
pub(super) fn split_file_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("file://")?;
    Some(rest.split_at(rest.find('/')?))
}

/// Whether the host of a `file://` URI names a machine called `local` (empty
/// when unknown). Short and full names match, as fish sends the short one and
/// macOS moves between `Mac`, `Mac.local` and `mac.lan` with the network; two
/// names that both carry a domain of several labels must be equal.
pub(super) fn host_matches(host: &str, local: &str) -> bool {
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") || (!local.is_empty() && host.eq_ignore_ascii_case(local)) {
        return true;
    }
    let (name, domain) = host.split_once('.').unwrap_or((host, ""));
    let (local_name, local_domain) = local.split_once('.').unwrap_or((local, ""));
    name.eq_ignore_ascii_case(local_name)
        && (domain.is_empty() || local_domain.is_empty() || !(domain.contains('.') || local_domain.contains('.')))
}

/// Whether the host of a `file://` URI is this machine. Shells read the name
/// once, when they start, so both the name first seen here and the current one
/// count. Neither read allocates or looks anything up on the network.
pub(super) fn is_local_host(host: &str) -> bool {
    static FIRST: std::sync::OnceLock<HostName> = std::sync::OnceLock::new();
    host_matches(host, FIRST.get_or_init(HostName::read).as_str()) || host_matches(host, HostName::read().as_str())
}

/// This machine's name as `gethostname` reports it (what `ls --hyperlink` and
/// shell integrations put in `file://` URIs), or "" if it cannot be read.
struct HostName([u8; 256]);

impl HostName {
    fn read() -> Self {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for `buf.len()` bytes; gethostname NUL-terminates within it or fails.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
            buf = [0; 256];
        }
        Self(buf)
    }

    fn as_str(&self) -> &str {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(self.0.len());
        std::str::from_utf8(&self.0[..len]).unwrap_or_default()
    }
}

/// Extract the path from an OSC 7 payload (`file://host/percent%20encoded/path`).
/// The caller checks the host.
pub(super) fn parse_osc7_path(payload: &[u8]) -> Option<String> {
    let (_, path) = split_file_uri(std::str::from_utf8(payload).ok()?)?;
    let mut out = Vec::with_capacity(path.len());
    let bytes = path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Decode the base64 of an OSC payload: at most 1 MiB of it, and without
/// spaces, which the image protocol's decoder lets through.
pub(super) fn decode_base64(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > 1 << 20 || data.contains(&b' ') {
        return None;
    }
    base64::decode(data)
}
