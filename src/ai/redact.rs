//! Pattern-based redaction of text that leaves the machine for an AI provider.
//!
//! This is a bounded safety net, not a guarantee: it recognises a fixed set of
//! well-known secret shapes (private keys, AWS access key ids, GitHub tokens,
//! `Bearer` tokens, `password=`-style assignments and the second half of a key
//! pair such as `AKIA...:<secret>`). Secrets in any other
//! form pass through unchanged, and an assignment whose value is shorter than
//! four characters is left alone to avoid rewriting ordinary prose such as
//! `tokens: 5`.
//!
//! Implemented as a zero-dependency linear scanner so no `regex` DFA engine or
//! heap tables are needed in the binary.

use std::borrow::Cow;

use crate::terminal::regex_lite::find_literal_cs;

type RedactPass = fn(&str) -> Option<(String, usize)>;

const BEARER_MARKER: &str = "[REDACTED:bearer]";
const AWS_MARKER: &str = "[REDACTED:aws-key]";
const GITHUB_MARKER: &str = "[REDACTED:github-token]";

/// `text` with every recognised secret replaced by `[REDACTED:kind]`, and how
/// many replacements were made. Unchanged text is returned without copying.
pub fn redact(text: &str) -> (Cow<'_, str>, usize) {
    let mut out = Cow::Borrowed(text);
    let mut total_count = 0;

    let passes: [RedactPass; 6] = [
        redact_private_keys,
        redact_aws_keys,
        redact_github_tokens,
        redact_bearer_tokens,
        redact_assignments,
        redact_key_pairs,
    ];

    for pass in passes {
        if let Some((replaced, hits)) = pass(&out) {
            total_count += hits;
            out = Cow::Owned(replaced);
        }
    }

    (out, total_count)
}

#[inline]
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_ident_char(b: u8) -> bool {
    is_word_byte(b) || matches!(b, b'.' | b'-')
}

#[inline]
fn at_word_start(bytes: &[u8], i: usize) -> bool {
    i == 0 || !is_word_byte(bytes[i - 1])
}

#[inline]
fn at_word_end(bytes: &[u8], i: usize) -> bool {
    i >= bytes.len() || !is_word_byte(bytes[i])
}

/// Rule 1: `-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)`
fn redact_private_keys(text: &str) -> Option<(String, usize)> {
    const BEGIN: &[u8] = b"-----BEGIN ";
    const PK_TAIL: &[u8] = b"PRIVATE KEY-----";
    const END: &[u8] = b"-----END ";

    let bytes = text.as_bytes();
    let mut pos = 0;
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;

    while let Some(off) = find_literal_cs(&bytes[pos..], BEGIN) {
        let start = pos + off;
        let label_start = start + BEGIN.len();
        let line_end = bytes[label_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |p| label_start + p);
        let Some(pk_off) = find_literal_cs(&bytes[label_start..line_end], PK_TAIL) else {
            pos = label_start;
            continue;
        };
        if !bytes[label_start..label_start + pk_off]
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
        {
            pos = label_start;
            continue;
        }
        let body_start = label_start + pk_off + PK_TAIL.len();
        // Search for `-----END [A-Z0-9 ]*PRIVATE KEY-----` or end of text.
        let mut match_end = bytes.len();
        let mut scan = body_start;
        while let Some(end_off) = find_literal_cs(&bytes[scan..], END) {
            let end_pos = scan + end_off;
            let end_label = end_pos + END.len();
            let end_line = bytes[end_label..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |p| end_label + p);
            if let Some(end_pk) = find_literal_cs(&bytes[end_label..end_line], PK_TAIL)
                && bytes[end_label..end_label + end_pk]
                    .iter()
                    .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
            {
                match_end = end_label + end_pk + PK_TAIL.len();
                break;
            }
            scan = end_label;
        }

        let matched = &text[start..match_end];
        if !matched.contains("[REDACTED:") {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last_copy..start]);
            buf.push_str("[REDACTED:private-key]");
            last_copy = match_end;
            hits += 1;
        }
        pos = match_end;
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// Rule 2: `\b(?:AKIA|ASIA|AGPA|AIDA|AROA|ANPA)[A-Z0-9]{16}\b`
fn redact_aws_keys(text: &str) -> Option<(String, usize)> {
    const PREFIXES: [[u8; 4]; 6] = [*b"AKIA", *b"ASIA", *b"AGPA", *b"AIDA", *b"AROA", *b"ANPA"];
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut i = 0;

    while i + 20 <= bytes.len() {
        if at_word_start(bytes, i)
            && PREFIXES.iter().any(|p| &bytes[i..i + 4] == p)
            && bytes[i + 4..i + 20].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && at_word_end(bytes, i + 20)
        {
            let matched = &text[i..i + 20];
            if !matched.contains("[REDACTED:") {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[last_copy..i]);
                buf.push_str(AWS_MARKER);
                last_copy = i + 20;
                hits += 1;
            }
            i += 20;
        } else {
            i += 1;
        }
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// Rule 3: `\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})\b`
fn redact_github_tokens(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut i = 0;

    while i < bytes.len() {
        if at_word_start(bytes, i) {
            if i + 40 <= bytes.len()
                && bytes[i] == b'g'
                && bytes[i + 1] == b'h'
                && matches!(bytes[i + 2], b'p' | b'o' | b'u' | b's' | b'r')
                && bytes[i + 3] == b'_'
            {
                let mut end = i + 4;
                while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                    end += 1;
                }
                if end - (i + 4) >= 36 && at_word_end(bytes, end) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last_copy..i]);
                    buf.push_str(GITHUB_MARKER);
                    last_copy = end;
                    hits += 1;
                    i = end;
                    continue;
                }
            } else if bytes[i..].starts_with(b"github_pat_") {
                let mut end = i + 11;
                while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                    end += 1;
                }
                if end - (i + 11) >= 22 && at_word_end(bytes, end) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last_copy..i]);
                    buf.push_str(GITHUB_MARKER);
                    last_copy = end;
                    hits += 1;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// Rule 4: `(?i)\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}`
///
/// The token can be a name, as in `token_type: bearer\npassword: ...`. Names are
/// not told apart, since a real token can contain `token` too: rule 5 takes the
/// marker for a name instead. A token such as `password=p@...` ends at the name, so
/// that rule 5 finds the whole value.
fn redact_bearer_tokens(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut i = 0;

    let is_bearer_tok = |b: u8| {
        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
    };

    while i + 15 <= bytes.len() {
        if at_word_start(bytes, i) && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer") && bytes[i + 6].is_ascii_whitespace() {
            let mut ws_end = i + 6;
            while ws_end < bytes.len() && bytes[ws_end].is_ascii_whitespace() {
                ws_end += 1;
            }
            let mut tok_end = ws_end;
            while tok_end < bytes.len() && is_bearer_tok(bytes[tok_end]) {
                tok_end += 1;
            }
            if tok_end - ws_end >= 8 {
                let matched = &text[i..tok_end];
                if !matched.contains("[REDACTED:") {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last_copy..ws_end]);
                    buf.push_str(BEARER_MARKER);
                    last_copy = assigned_name_end(text, ws_end, tok_end).unwrap_or(tok_end);
                    hits += 1;
                }
                // The token can end in the `Bearer` of the next one: `AUTHORIZATION=Bearer`.
                let word = tok_end - b"bearer".len();
                let is_scheme = at_word_start(bytes, word) && bytes[word..tok_end].eq_ignore_ascii_case(b"bearer");
                i = if is_scheme { word } else { tok_end };
                continue;
            }
        }
        i += 1;
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// End of the first secret name in `text[start..end]` that is followed by `=` and
/// a value rule 5 replaces. The `=` of base64 padding has no such value.
fn assigned_name_end(text: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut name_start = start;
    for at in start..end {
        if bytes[at] == b'='
            && has_secret_keyword(&bytes[name_start..at])
            && let Some(value) = assigned_value_start(bytes, at)
            && let (_, Some(value_end)) = unquoted_name_value_ends(text, value)
            && !is_replaced(&text[value..value_end])
        {
            return Some(at);
        }
        if !is_ident_char(bytes[at]) {
            name_start = at + 1;
        }
    }
    None
}

/// Rule 5: `(?i)\b([A-Za-z0-9_.-]*(?:password|passwd|secret|token|api[_-]?key|access[_-]?key)[A-Za-z0-9_.-]*\s*[=:]\s*)("[^"\n]{4,}"|'[^'\n]{4,}'|[^\s"']{4,})`
///
/// A quoted name, as in JSON, matches only with a quoted value on the same line:
/// `(?i)(?<q>\\?["'])<name>\k<q>[ \t]*[=:][ \t]*<value>`, where `<value>` is quoted
/// with `"` or `'` and escaped like the name (`\"` is JSON inside a shell string).
/// Bare values are left out: `null`, `true` and numbers are not secrets, and
/// taking `{password:` as the value of `"secret"` would leave the nested one.
///
/// Escaped quotes do not end a quoted value. That reading, and the quoted name,
/// only add to what the regex above removes: `resume` moves as it would without
/// them, and overlapping values merge into one replacement. Quoted names are
/// looked for before `resume` too, since `secrets:` takes the `"db_password"` on
/// the next line as its value.
///
/// So are unquoted names. A bare value ends at a blank or a quote, so in
/// `{secrets: {password:"..."}}` it is `{password:`, and the value of the name
/// inside it starts where it ends: that value is replaced as well.
///
/// The marker of rule 4 counts as an unquoted name, since it can stand for one.
fn redact_assignments(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut i = 0;
    // End of the last value of an unquoted name. A name before it is part of that
    // value, and only counts when its own value starts at or after this. It never
    // moves this: a name inside its value can have a longer one (`token` in
    // `secret: password: 'abc token="..." x"`), whose end would then be kept.
    let mut resume = 0;
    // The same for markers, apart from `resume` so that they never move it.
    let mut marker_resume = 0;

    while i < bytes.len() {
        let is_marker = bytes[i..].starts_with(BEARER_MARKER.as_bytes());
        if is_marker || at_word_start(bytes, i) && is_ident_char(bytes[i]) {
            let key_start = i;
            let key_end = if is_marker {
                i + BEARER_MARKER.len()
            } else {
                bytes[i..].iter().position(|&b| !is_ident_char(b)).map_or(bytes.len(), |len| i + len)
            };
            if is_marker || has_secret_keyword(&bytes[key_start..key_end]) {
                let resume = if is_marker { &mut marker_resume } else { &mut resume };
                let mut replace = |start: usize, end: usize| {
                    if start < last_copy {
                        last_copy = last_copy.max(end);
                        return;
                    }
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last_copy..start]);
                    buf.push_str("[REDACTED:secret]");
                    last_copy = end;
                    hits += 1;
                };
                if let Some((start, end)) = quoted_name_value(text, key_start, key_end)
                    && !is_replaced(&text[start..end])
                {
                    replace(start, end);
                }
                // Comparing with `resume` before parsing keeps the scan linear: names in
                // one long value would each parse it to its end. The end of that value
                // can still be the opening quote of the next one: in
                // `"token:"; password="..."` it pairs with the quote after `token:`.
                if let Some(start) = assigned_value_start(bytes, key_end)
                    && start + opening_quote_len(&bytes[start..]) >= *resume
                {
                    let (plain_end, full_end) = unquoted_name_value_ends(text, start);
                    if let Some(end) = full_end
                        && !is_replaced(&text[start..end])
                    {
                        replace(start, end);
                    }
                    if key_start >= *resume {
                        *resume = plain_end.unwrap_or(*resume);
                    }
                }
            }
            i = key_end;
        } else {
            i += 1;
        }
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// Rule 6: the second half of a pair whose first half rule 2 or 3 replaced, as in
/// `curl -u AKIA...:<secret>` or `https://ghp_...:<secret>@host`.
///
/// It runs last: before rule 5 it could take a name, as in `AKIA...:password="..."`,
/// and leave the value of that name.
fn redact_key_pairs(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut pos = 0;

    while let Some(off) = find_literal_cs(&bytes[pos..], b"[REDACTED:") {
        let key_start = pos + off;
        let Some(marker) = [AWS_MARKER, GITHUB_MARKER].into_iter().find(|m| text[key_start..].starts_with(m)) else {
            pos = key_start + 1;
            continue;
        };
        let key_end = key_start + marker.len();
        pos = key_end;
        if let Some((start, end)) =
            joined_value(text, key_start, key_end).or_else(|| aws_secret_after(bytes, key_end))
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last_copy..start]);
            buf.push_str("[REDACTED:secret]");
            last_copy = end;
            hits += 1;
            pos = end;
        }
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// The value joined to the key at `key_start..key_end` by `:` or `=` without a
/// blank, which would be prose. A bare one ends like that of rule 5, or before the
/// host of a URL. Ports, line numbers and paths are kept.
fn joined_value(text: &str, key_start: usize, key_end: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if !matches!(bytes.get(key_end), Some(b':' | b'=')) {
        return None;
    }
    let start = key_end + 1;
    let quote = opening_quote_len(&bytes[start..]);
    if quote > 0 {
        // Other text after the quote means that it closes a string: `"AKIA...:", "x"`.
        let opens = text[start + quote..].chars().next().is_some_and(char::is_alphanumeric);
        let end = quoted_value_end(text, start, quote == 2).filter(|_| opens)?;
        return Some((start, end));
    }
    // Already replaced, or a key with a second half of its own.
    if marker_len(&text[start..]).is_some() {
        return None;
    }
    let end = parse_assignment_value(text, start)?;
    let value = &text[start..end];
    if text[..key_start].ends_with("://")
        && let Some(host) = value.rfind('@')
    {
        return (host > 0).then_some((start, start + host));
    }
    // A kept value holds no other key, so no text is parsed twice.
    let is_path = ["/", "./", "../", "~/"].iter().any(|p| value.starts_with(p)) && !value.contains("[REDACTED:");
    (!is_path && !is_position(value)).then_some((start, end))
}

/// Whether `value` can be a port or a line and column: `443`, `12:5:`.
fn is_position(value: &str) -> bool {
    const MAX_DIGITS: usize = 5;
    value.bytes().all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b',' | b';' | b')' | b']' | b'}'))
        && value.split(|c: char| !c.is_ascii_digit()).all(|digits| digits.len() <= MAX_DIGITS)
}

/// An AWS secret access key separated from the key id before it only by blanks and
/// punctuation, as in the CSV file of the AWS console. Its shape tells it from prose.
fn aws_secret_after(bytes: &[u8], key_end: usize) -> Option<(usize, usize)> {
    const LEN: usize = 40;
    let is_separator =
        |b: &u8| b.is_ascii_whitespace() || matches!(b, b':' | b'=' | b',' | b'|' | b'"' | b'\'' | b'\\');
    let start = key_end + bytes[key_end..].iter().take_while(|b| is_separator(b)).count();
    let run = bytes[start..]
        .iter()
        .take(LEN + 1)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+'))
        .count();
    let secret = &bytes[start..start + run];
    (start > key_end
        && run == LEN
        && secret.iter().any(u8::is_ascii_uppercase)
        && secret.iter().any(u8::is_ascii_lowercase)
        && secret.iter().any(u8::is_ascii_digit))
    .then_some((start, start + LEN))
}

fn has_secret_keyword(ident: &[u8]) -> bool {
    let mut lower = [0u8; 128];
    let len = ident.len().min(lower.len());
    for (dst, &src) in lower[..len].iter_mut().zip(&ident[..len]) {
        *dst = src.to_ascii_lowercase();
    }
    let s = &lower[..len];
    for kw in [b"password".as_slice(), b"passwd", b"secret", b"token", b"apikey", b"api_key", b"api-key", b"accesskey", b"access_key", b"access-key"] {
        if find_literal_cs(s, kw).is_some() {
            return true;
        }
    }
    false
}

/// Where the value assigned to the unquoted name ending at `key_end` starts.
fn assigned_value_start(bytes: &[u8], key_end: usize) -> Option<usize> {
    let skip_whitespace = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    let sep = skip_whitespace(key_end);
    matches!(bytes.get(sep), Some(b'=' | b':')).then(|| skip_whitespace(sep + 1))
}

/// Ends of the value at `start` of an unquoted name: as the regex of rule 5 has it,
/// and with escaped quotes read as part of the value or as its delimiters.
fn unquoted_name_value_ends(text: &str, start: usize) -> (Option<usize>, Option<usize>) {
    let plain_end = parse_assignment_value(text, start);
    let full_end = plain_end
        .max(quoted_value_end(text, start, false))
        .max(quoted_value_end(text, start, true));
    (plain_end, full_end)
}

/// Length of the quote, plain or escaped, that `value` opens with; 0 if none.
fn opening_quote_len(value: &[u8]) -> usize {
    match value {
        [b'\\', b'"' | b'\'', ..] => 2,
        [b'"' | b'\'', ..] => 1,
        _ => 0,
    }
}

/// The range of the quoted value assigned to the name at `key_start..key_end`
/// when that name is itself quoted.
fn quoted_name_value(text: &str, key_start: usize, key_end: usize) -> Option<(usize, usize)> {
    const QUOTES: [&[u8]; 4] = [b"\"", b"'", b"\\\"", b"\\'"];
    let bytes = text.as_bytes();
    let quote = QUOTES
        .into_iter()
        .find(|q| bytes[..key_start].ends_with(q) && bytes[key_end..].starts_with(q))?;
    let skip_blanks = |mut at: usize| {
        while matches!(bytes.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        at
    };
    let sep = skip_blanks(key_end + quote.len());
    if !matches!(bytes.get(sep), Some(b'=' | b':')) {
        return None;
    }
    let start = skip_blanks(sep + 1);
    Some((start, quoted_value_end(text, start, quote.len() == 2)?))
}

/// Length of the `[REDACTED:kind]` marker that `text` starts with.
fn marker_len(text: &str) -> Option<usize> {
    let kind = text.strip_prefix("[REDACTED:")?;
    let end = kind.bytes().position(|b| !b.is_ascii_lowercase() && b != b'-')?;
    (kind.as_bytes()[end] == b']').then_some(text.len() - kind.len() + end + 1)
}

/// Whether earlier rules left nothing of this value to hide: a quoted one is
/// just a marker, after `Bearer ` for that rule, and a bare one has no letter or
/// digit outside its markers (it can hold the brackets that follow the value).
fn is_replaced(value: &str) -> bool {
    if value.trim_start_matches('\\').starts_with(['"', '\'']) {
        let inner = value.trim_matches(['\\', '"', '\'']);
        let inner = match inner.split_once(|c: char| c.is_ascii_whitespace()) {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => rest.trim_ascii_start(),
            _ => inner,
        };
        return marker_len(inner) == Some(inner.len());
    }
    let mut rest = value;
    let mut found = false;
    while let Some(next) = rest.chars().next() {
        if let Some(end) = marker_len(rest) {
            found = true;
            rest = &rest[end..];
        } else if next.is_alphanumeric() {
            return false;
        } else {
            rest = &rest[next.len_utf8()..];
        }
    }
    found
}

/// End of the quoted value at `start`, which has at least four characters and
/// closes on its line. Escaped quotes inside it are skipped, unless that finds
/// no end (`"C:\dir\"`): then the first of them closes it. With `escaped`, the
/// whole value is inside another string: `\"` delimits it and `\\\"` is a quote.
fn quoted_value_end(text: &str, start: usize, escaped: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let prefix = usize::from(escaped);
    if escaped && bytes.get(start) != Some(&b'\\') {
        return None;
    }
    let quote = *bytes.get(start + prefix).filter(|b| matches!(b, b'"' | b'\''))?;
    let is_delimiter =
        |at: usize| bytes.get(at + prefix) == Some(&quote) && (!escaped || bytes[at] == b'\\');
    let next_char = |at: usize| match text[at..].chars().next() {
        Some(c) if c != '\n' => at + c.len_utf8(),
        _ => at,
    };

    let mut first_escaped = None;
    let mut chars = 0usize;
    let mut pos = start + prefix + 1;
    while pos < bytes.len() && bytes[pos] != b'\n' {
        if is_delimiter(pos) {
            return (chars >= 4).then_some(pos + prefix + 1);
        }
        let mut next = next_char(pos);
        // One backslash, which is itself escaped (`\\`) inside another string.
        if bytes[pos..].starts_with(if escaped { br"\\" } else { br"\" }) {
            let target = pos + prefix + 1;
            next = next_char(target);
            if is_delimiter(target) {
                next = target + prefix + 1;
                let before = chars + prefix + 1;
                first_escaped = first_escaped.or((before >= 4).then_some(next));
            } else if escaped && bytes[target..].starts_with(br"\\") {
                next = target + 2;
            }
        }
        chars += text[pos..next].chars().count();
        pos = next;
    }
    first_escaped
}

fn parse_assignment_value(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let first = bytes[start];
    if first == b'"' || first == b'\'' {
        let mut end = start + 1;
        let mut chars = 0usize;
        while end < bytes.len() && bytes[end] != first && bytes[end] != b'\n' {
            let step = text[end..].chars().next().map_or(1, char::len_utf8);
            end += step;
            chars += 1;
        }
        if end < bytes.len() && bytes[end] == first && chars >= 4 {
            return Some(end + 1);
        }
        None
    } else {
        let mut end = start;
        let mut chars = 0usize;
        while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'"' && bytes[end] != b'\'' {
            let step = text[end..].chars().next().map_or(1, char::len_utf8);
            end += step;
            chars += 1;
        }
        (chars >= 4).then_some(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(text: &str) -> (String, usize) {
        let (out, n) = redact(text);
        (out.into_owned(), n)
    }

    #[test]
    fn ordinary_text_is_returned_unchanged_without_copying() {
        for text in [
            "ls -la /tmp",
            "the password prompt appeared",
            "tokens: 5",
            "error: missing file",
            "git push origin main",
            "export PATH=/usr/bin",
            "Bearer",
            "",
        ] {
            let (out, n) = redact(text);
            assert_eq!(n, 0, "{text}");
            assert!(matches!(out, Cow::Borrowed(_)), "{text}");
        }
    }

    #[test]
    fn aws_and_github_tokens_are_replaced() {
        let (out, n) = clean("key AKIAIOSFODNN7EXAMPLE and ghp_abcdefghijklmnopqrstuvwxyz0123456789 end");
        assert_eq!(out, "key [REDACTED:aws-key] and [REDACTED:github-token] end");
        assert_eq!(n, 2);
        let (out, _) = clean("github_pat_11ABCDEFG0123456789_abcdefghij");
        assert_eq!(out, "[REDACTED:github-token]");
    }

    #[test]
    fn bearer_tokens_keep_the_scheme_word() {
        let (out, n) = clean("curl -H 'Authorization: Bearer eyJhbGciOi.abc-def_123'");
        assert_eq!(out, "curl -H 'Authorization: Bearer [REDACTED:bearer]'");
        assert_eq!(n, 1);
    }

    #[test]
    fn assignments_keep_the_name_and_drop_the_value() {
        let (out, n) = clean("password=LITTY_FAKE_PROBE_074\nAPI_KEY: \"abc def ghi\"\nmy-token = 's3cr3t!'");
        assert_eq!(
            out,
            "password=[REDACTED:secret]\nAPI_KEY: [REDACTED:secret]\nmy-token = [REDACTED:secret]"
        );
        assert_eq!(n, 3);
    }

    #[test]
    fn json_members_with_a_quoted_name_drop_the_value() {
        // The unquoted name is the control: only the quotes around it differ.
        assert_eq!(clean(r#"{api_key: "FAKE_VALUE_0123"}"#), (r#"{api_key: [REDACTED:secret]}"#.into(), 1));
        for (text, expected) in [
            (r#"{"api_key": "FAKE_VALUE_0123"}"#, r#"{"api_key": [REDACTED:secret]}"#),
            (r#"{"api_key":"FAKE_VALUE_0123"}"#, r#"{"api_key":[REDACTED:secret]}"#),
            (r#"{"api_key" : "FAKE_VALUE_0123"}"#, r#"{"api_key" : [REDACTED:secret]}"#),
        ] {
            assert_eq!(clean(text), (expected.into(), 1), "{text}");
        }
    }

    /// Checks each `(input, output, replacements)` row, and a second pass over it.
    fn check(rows: &[(&str, &str, usize)]) {
        for &(text, expected, hits) in rows {
            assert_eq!(clean(text), (expected.into(), hits), "{text}");
            check_second_pass(text);
        }
    }

    /// Text right after a removed quoted value joins its marker as one bare value,
    /// which has more in it than the marker: a second pass hides that text too.
    const SECOND_PASS_HIDES_MORE: [&str; 5] = [
        r#"password="C:\dir\" user="bob" path="x""#,
        "token:'FAKE_VALUE_0123'xx",
        r#"echo "Enter token:"; echo "done""#,
        r#"password="abcd token="; echo "done""#,
        "curl -H 'Authorization: Bearer FAKEtoken=' https://host/ -d 'x'",
    ];

    fn check_second_pass(text: &str) {
        let (once, _) = clean(text);
        let (twice, hits) = clean(&once);
        if SECOND_PASS_HIDES_MORE.contains(&text) {
            assert_ne!(twice, once, "{text}");
            let once = without_markers(&once);
            let mut left = once.chars();
            assert!(without_markers(&twice).chars().all(|c| left.any(|l| l == c)), "{text} -> {twice}");
        } else {
            assert_eq!((twice, hits), (once, 0), "second pass: {text}");
        }
    }

    fn without_markers(text: &str) -> String {
        let mut parts = text.split("[REDACTED:");
        let first = parts.next().unwrap_or_default().to_string();
        parts.fold(first, |kept, part| kept + part.split_once(']').map_or(part, |(_, after)| after))
    }

    #[test]
    fn a_second_pass_never_brings_text_back() {
        check(&[("token:'FAKE_VALUE_0123'xx", "token:[REDACTED:secret]xx", 1)]);
        // The inputs of the tests that do not use `check`.
        for text in [
            "key AKIAIOSFODNN7EXAMPLE and ghp_abcdefghijklmnopqrstuvwxyz0123456789 end",
            "github_pat_11ABCDEFG0123456789_abcdefghij",
            "curl -H 'Authorization: Bearer eyJhbGciOi.abc-def_123'",
            "password=LITTY_FAKE_PROBE_074\nAPI_KEY: \"abc def ghi\"\nmy-token = 's3cr3t!'",
            r#"{api_key: "FAKE_VALUE_0123"}"#,
            r#"{"api_key": "FAKE_VALUE_0123"}"#,
            r#"{"api_key":"FAKE_VALUE_0123"}"#,
            r#"{"api_key" : "FAKE_VALUE_0123"}"#,
            "password=abc",
            "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEow\nIBAAKC\n-----END RSA PRIVATE KEY-----\nafter",
            "x\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1r",
        ] {
            check_second_pass(text);
        }
    }

    #[test]
    fn quoted_names_match_in_every_notation() {
        check(&[
            ("{'api_key': 'FAKE_VALUE_0123'}", "{'api_key': [REDACTED:secret]}", 1),
            (r#"{"api_key": 'FAKE_VALUE_0123'}"#, r#"{"api_key": [REDACTED:secret]}"#, 1),
            ("\"api_key\"\t=\t\"FAKE_VALUE_0123\"", "\"api_key\"\t=\t[REDACTED:secret]", 1),
            (r#"{"apiKey": "FAKE_VALUE_0123"}"#, r#"{"apiKey": [REDACTED:secret]}"#, 1),
            (r#"{"accessToken": "FAKE_VALUE_0123"}"#, r#"{"accessToken": [REDACTED:secret]}"#, 1),
            (r#"{"openai_api_key": "FAKE_VALUE_0123"}"#, r#"{"openai_api_key": [REDACTED:secret]}"#, 1),
            (r#"é"token": "FAKE_é_0123"é"#, r#"é"token": [REDACTED:secret]é"#, 1),
            (r#"{"password": "éééé"}"#, r#"{"password": [REDACTED:secret]}"#, 1),
            (
                r#"{"password":"FAKE_VALUE_0123","token":"FAKE_VALUE_4567"}"#,
                r#"{"password":[REDACTED:secret],"token":[REDACTED:secret]}"#,
                2,
            ),
            (
                "{\n  \"user\": \"bob\",\n  \"password\": \"FAKE_VALUE_0123\",\n  \"n\": 1\n}",
                "{\n  \"user\": \"bob\",\n  \"password\": [REDACTED:secret],\n  \"n\": 1\n}",
                1,
            ),
        ]);
    }

    #[test]
    fn json_inside_a_shell_string_is_covered() {
        check(&[
            (
                r#"curl -d "{\"user\": \"bob\", \"password\": \"FAKE_VALUE_0123\"}""#,
                r#"curl -d "{\"user\": \"bob\", \"password\": [REDACTED:secret]}""#,
                1,
            ),
            (r"'{\'token\':\'FAKE_VALUE_0123\'}'", r"'{\'token\':[REDACTED:secret]}'", 1),
            (r#""{\"token\": \"ab\\\"FAKETAIL\"}""#, r#""{\"token\": [REDACTED:secret]}""#, 1),
            (r#""{\"token\": \"abcd\\\\\", \"n\": 1}""#, r#""{\"token\": [REDACTED:secret], \"n\": 1}""#, 1),
            (r#""{\"token\": \"C:\\dir\\\"}""#, r#""{\"token\": [REDACTED:secret]}""#, 1),
            (r#""{\"token\": \"abc\"}""#, r#""{\"token\": \"abc\"}""#, 0),
            // The name and the value must be escaped alike.
            (r#""token": \"FAKE_VALUE_0123\""#, r#""token": \"FAKE_VALUE_0123\""#, 0),
        ]);
    }

    #[test]
    fn escaped_quotes_do_not_end_a_value() {
        check(&[
            (r#"{"password": "ab\"FAKETAIL"}"#, r#"{"password": [REDACTED:secret]}"#, 1),
            (r#"{"password": "abcd\"FAKETAIL"}"#, r#"{"password": [REDACTED:secret]}"#, 1),
            (r#"{"password": "abcd\\", "n": 1}"#, r#"{"password": [REDACTED:secret], "n": 1}"#, 1),
            (r#"password: "abcd\"FAKETAIL""#, "password: [REDACTED:secret]", 1),
            (r#"password: "ab\"FAKETAIL""#, "password: [REDACTED:secret]", 1),
            // No other end: the backslash belongs to the value.
            (r#"password="C:\dir\""#, "password=[REDACTED:secret]", 1),
            (r#"{"password": "C:\dir\"}"#, r#"{"password": [REDACTED:secret]}"#, 1),
            // A later quote on the line looks like the end: more is hidden, never less.
            (r#"password="C:\dir\" user="bob" path="x""#, r#"password=[REDACTED:secret]bob" path="x""#, 1),
            ("password=\"C:\\dir\\\"\n\"x\"", "password=[REDACTED:secret]\n\"x\"", 1),
        ]);
    }

    #[test]
    fn quoted_names_without_a_quoted_secret_are_left_alone() {
        for text in [
            r#"{"token": null, "password": true, "secret": false}"#,
            r#"{"max_tokens": 4096, "token": 12345678}"#,
            r#"{"secret": {"name": "bob"}}"#,
            r#"{"tokens": ["a", "b"]}"#,
            r#"{"password": "abc", "token": ""}"#,
            r#"{"name": "FAKE_VALUE_0123"}"#,
            r#"the "secret": nothing to see"#,
            r#"the "password" prompt"#,
            r#""api_key': "FAKE_VALUE_0123""#,
            "\"api_key\":\n\"FAKE_VALUE_0123\"",
            r#"{"password": "unterminated"#,
            r#""token":"#,
            r#""token": "\"#,
            r#"\"token\": \"abcd\\"#,
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn a_quoted_name_never_hides_an_assignment_nested_after_it() {
        check(&[
            ("\"secret\":\n  password: FAKE_VALUE_0123", "\"secret\":\n  password: [REDACTED:secret]", 1),
            (r#"{"secret":{password:"FAKE_VALUE_0123"}}"#, r#"{"secret":{password:[REDACTED:secret]}}"#, 1),
            (r#"{"secret":{"password":"FAKE_VALUE_0123"}}"#, r#"{"secret":{"password":[REDACTED:secret]}}"#, 1),
            // Values that overlap merge instead of leaving the end of the second.
            (r#""secret": "password="FAKE_VALUE_0123""#, r#""secret": [REDACTED:secret]"#, 1),
            (r#"password: "abcd\" token="FAKE_VALUE_0123""#, "password: [REDACTED:secret]", 1),
        ]);
    }

    #[test]
    fn a_quoted_name_inside_the_value_of_another_name_is_still_found() {
        check(&[
            (
                "secrets:\n  \"db_password\": \"FAKE_VALUE_0123\"",
                "secrets:\n  [REDACTED:secret]: [REDACTED:secret]",
                2,
            ),
            (
                "secrets:\n  'db_password': 'FAKE_VALUE_0123'",
                "secrets:\n  [REDACTED:secret]: [REDACTED:secret]",
                2,
            ),
            (
                r#"invalid token: "api_key": "FAKE_VALUE_0123""#,
                "invalid token: [REDACTED:secret]: [REDACTED:secret]",
                2,
            ),
            // The bare value ends at the quote before the name.
            (
                r#"token={abc,"api_key":"FAKE_VALUE_0123"}"#,
                r#"token=[REDACTED:secret]"api_key":[REDACTED:secret]}"#,
                2,
            ),
        ]);
    }

    #[test]
    fn an_unquoted_name_inside_the_value_of_another_name_is_still_found() {
        check(&[
            (
                r#"{secrets: {password:"FAKE_VALUE_0123"}}"#,
                "{secrets: [REDACTED:secret][REDACTED:secret]}}",
                2,
            ),
            (
                "{secrets: {password: 'FAKE_VALUE_0123'}}",
                "{secrets: [REDACTED:secret] [REDACTED:secret]}}",
                2,
            ),
            (r#"token=abcd,secret:"FAKE_VALUE_0123""#, "token=[REDACTED:secret][REDACTED:secret]", 2),
            ("token=abcd,secret='FAKE_é_0123' é", "token=[REDACTED:secret][REDACTED:secret] é", 2),
            ("token=abcd,secret = FAKE_VALUE_0123", "token=[REDACTED:secret] = [REDACTED:secret]", 2),
            (
                "secret:\n  password: FAKE_VALUE_0123\n  n: 1",
                "secret:\n  [REDACTED:secret] [REDACTED:secret]\n  n: 1",
                2,
            ),
            (
                "secret:\r\n\tpassword: FAKE_VALUE_0123\r\n",
                "secret:\r\n\t[REDACTED:secret] [REDACTED:secret]\r\n",
                2,
            ),
            // The value of a nested name can be a third name.
            (
                "secret: token: password: FAKE_VALUE_0123",
                "secret: [REDACTED:secret] [REDACTED:secret] [REDACTED:secret]",
                3,
            ),
            (
                r#"{a_secret:{b_secret:{password:"FAKE_VALUE_0123"}}}"#,
                "{a_secret:[REDACTED:secret][REDACTED:secret]}}}",
                2,
            ),
        ]);
    }

    #[test]
    fn a_value_that_ends_after_the_nested_one_it_starts_in_is_replaced_to_its_end() {
        check(&[(
            r#"secret: password: 'abc token="FAKE' x""#,
            "secret: [REDACTED:secret] [REDACTED:secret]",
            2,
        )]);
    }

    #[test]
    fn a_value_an_earlier_rule_replaced_only_in_part_is_replaced_whole() {
        check(&[
            (
                "https://host/?access_key=AKIAIOSFODNN7EXAMPLE&secret_key=FAKE_VALUE_0123 next",
                "https://host/?access_key=[REDACTED:secret] next",
                2,
            ),
            (
                "AccessKeyId=AKIAIOSFODNN7EXAMPLE;SecretAccessKey=FAKE_VALUE_0123;Region=x",
                "AccessKeyId=[REDACTED:secret]",
                2,
            ),
            ("token=AKIAIOSFODNN7EXAMPLE,secret=FAKE_VALUE_0123", "token=[REDACTED:secret]", 2),
            ("password: FAKE_VALUE,AKIAIOSFODNN7EXAMPLE", "password: [REDACTED:secret]", 2),
            ("password=AKIAIOSFODNN7EXAMPLE:FAKE_VALUE_0123", "password=[REDACTED:secret]", 2),
            (r#"password="AKIAIOSFODNN7EXAMPLE FAKE_VALUE_0123""#, "password=[REDACTED:secret]", 2),
            // A marker typed into the text hides nothing either.
            ("password=[REDACTED:x],token=FAKE_VALUE_0123", "password=[REDACTED:secret]", 1),
            ("password=FAKE_VALUE_0123[REDACTED:x]", "password=[REDACTED:secret]", 1),
            ("password=[REDACTED:FAKE_VALUE_0123", "password=[REDACTED:secret]", 1),
            (
                "secret: password: [REDACTED:aws-key],token=FAKE_VALUE_0123",
                "secret: [REDACTED:secret] [REDACTED:secret]",
                2,
            ),
        ]);
    }

    #[test]
    fn a_value_with_nothing_left_beside_its_markers_is_kept() {
        check(&[
            ("{a: {token:AKIAIOSFODNN7EXAMPLE}}", "{a: {token:[REDACTED:aws-key]}}", 1),
            ("token=[REDACTED:secret][REDACTED:secret]}}", "token=[REDACTED:secret][REDACTED:secret]}}", 0),
            ("token=AKIAIOSFODNN7EXAMPLE, next", "token=[REDACTED:aws-key], next", 1),
            (r#"token="AKIAIOSFODNN7EXAMPLE""#, r#"token="[REDACTED:aws-key]""#, 1),
            (r#"token="Bearer FAKEFAKE1""#, r#"token="Bearer [REDACTED:bearer]""#, 1),
            ("token: Bearer FAKEFAKE1", "token: [REDACTED:secret] [REDACTED:bearer]", 2),
            // Without a marker, punctuation is a value like any other.
            ("password=!!!!", "password=[REDACTED:secret]", 1),
        ]);
    }

    #[test]
    fn an_unquoted_name_with_an_escaped_quoted_value_is_covered() {
        check(&[
            // The bare value of the first name takes the backslash: one replacement.
            (r#"{secrets: {password:\"FAKE_VALUE_0123\"}}"#, "{secrets: [REDACTED:secret]}}", 1),
            (r#"token=abcd,secret:\"FAKE_VALUE_0123\""#, "token=[REDACTED:secret]", 1),
            (r"token=abcd,secret:\'FAKE_VALUE_0123\'", "token=[REDACTED:secret]", 1),
            (
                r#"{secrets: {password: \"FAKE_VALUE_0123\"}}"#,
                "{secrets: [REDACTED:secret] [REDACTED:secret]}}",
                2,
            ),
            (r#"curl -d "{password:\"FAKE_VALUE_0123\"}""#, r#"curl -d "{password:[REDACTED:secret]}""#, 1),
            (r"curl -d $'{password:\'FAKE VALUE\'}'", r"curl -d $'{password:[REDACTED:secret]}'", 1),
            (
                r#"bash -c "export API_TOKEN=\"FAKE_VALUE_0123\"""#,
                r#"bash -c "export API_TOKEN=[REDACTED:secret]""#,
                1,
            ),
            (
                r"bash -c $'export API_TOKEN=\'FAKE_VALUE_0123\''",
                r"bash -c $'export API_TOKEN=[REDACTED:secret]'",
                1,
            ),
            // Only a backslash which is the whole start of the nested value counts.
            (r#"password=abc\ token="FAKE_VALUE_0123""#, "password=[REDACTED:secret] token=[REDACTED:secret]", 2),
            (r#"secret=C:\dir\"FAKE_VALUE_0123""#, r#"secret=[REDACTED:secret]"FAKE_VALUE_0123""#, 1),
            (r#"secret=C:\token:\dir\"FAKE_VALUE_0123""#, r#"secret=[REDACTED:secret]"FAKE_VALUE_0123""#, 1),
            // A backslash that escapes no quote starts a bare value.
            (r"password=\abcd next", "password=[REDACTED:secret] next", 1),
            (r#"password=\"abc\""#, r#"password=\"abc\""#, 0),
        ]);
    }

    #[test]
    fn a_quoted_string_that_ends_in_a_name_does_not_hide_the_next_value() {
        check(&[
            // The quote after `token:` pairs with the one that opens the secret, so
            // the text between the two strings is hidden with it.
            (
                r#"echo "Enter token:"; export API_PASSWORD="FAKE_VALUE_0123""#,
                r#"echo "Enter token:[REDACTED:secret]"#,
                1,
            ),
            (
                "printf 'Password: '; PASSWORD='FAKE_VALUE_0123' ./run",
                "printf 'Password: [REDACTED:secret] ./run",
                1,
            ),
            (
                r#"{hint: "enter token:", password: "FAKE_VALUE_0123"}"#,
                r#"{hint: "enter token:[REDACTED:secret]}"#,
                1,
            ),
            (r#"token: "password: "FAKE_VALUE_0123""#, "token: [REDACTED:secret]", 1),
            (
                r#"sh -c "echo \"Enter token:\"; password=\"FAKE_VALUE_0123\"""#,
                r#"sh -c "echo \"Enter token:[REDACTED:secret]""#,
                1,
            ),
            (r#""Enter token:"secret:\"FAKE_VALUE_0123\""#, r#""Enter token:[REDACTED:secret]"#, 1),
            (r#"{hint: "token:", secret = \"FAKE_VALUE_0123\""#, r#"{hint: "token:[REDACTED:secret]"#, 1),
            // Names after the hidden part are found as usual.
            (
                r#"echo "token:"; A_SECRET="FAKE_VALUE_0123"; B_SECRET="FAKE_VALUE_4567""#,
                r#"echo "token:[REDACTED:secret]; B_SECRET=[REDACTED:secret]"#,
                2,
            ),
            (r#"echo "Enter token:"; echo "done""#, r#"echo "Enter token:[REDACTED:secret]done""#, 1),
            // A name at the end of a value takes the text up to the next quote.
            (r#"password="abcd token="; echo "done""#, r#"password=[REDACTED:secret]done""#, 1),
            (r#"password="abcd token="; echo done"#, "password=[REDACTED:secret]; echo done", 1),
        ]);
    }

    #[test]
    fn a_name_the_bearer_rule_took_for_a_token_still_hides_its_value() {
        check(&[
            (
                "token_type: bearer\naccess_token: FAKE_VALUE_0123",
                "token_type: [REDACTED:secret]\n[REDACTED:bearer]: [REDACTED:secret]",
                3,
            ),
            (
                "auth: Bearer\npassword: FAKE_VALUE_0123",
                "auth: Bearer\n[REDACTED:bearer]: [REDACTED:secret]",
                2,
            ),
            (
                "auth:\r\n  type: bearer\r\n  access_token: 'FAKE VALUE'\r\n  n: 1\r\n",
                "auth:\r\n  type: bearer\r\n  [REDACTED:bearer]: [REDACTED:secret]\r\n  n: 1\r\n",
                2,
            ),
            (r#"Bearer access_token="FAKE_VALUE_0123""#, "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            (r#"Bearer access_token=\"FAKE_VALUE_0123\""#, "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            ("Bearer access_token= FAKE_VALUE_0123", "Bearer [REDACTED:bearer]= [REDACTED:secret]", 2),
            ("Bearer access_token = FAKE_VALUE_0123", "Bearer [REDACTED:bearer] = [REDACTED:secret]", 2),
            ("Bearer x/access_token='FAKE_VALUE_0123'", "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            (
                "bearer\nbearer\naccess_token: FAKE_VALUE_0123",
                "bearer\nbearer\n[REDACTED:bearer]: [REDACTED:secret]",
                2,
            ),
            (
                "Bearer access_token: Bearer FAKEFAKE1",
                "Bearer [REDACTED:bearer]: [REDACTED:secret] [REDACTED:bearer]",
                3,
            ),
            (
                r#"Bearer access_token="Bearer FAKEFAKE1""#,
                r#"Bearer [REDACTED:bearer]="Bearer [REDACTED:bearer]""#,
                2,
            ),
            // A name in the hidden value can have a longer one, as after a plain name.
            (
                r#"Bearer FAKEFAKE1: 'abc token="FAKE' x""#,
                "Bearer [REDACTED:bearer]: [REDACTED:secret]",
                2,
            ),
        ]);
    }

    #[test]
    fn a_value_the_bearer_rule_took_only_the_start_of_is_replaced_whole() {
        check(&[
            ("Bearer password=p@FAKE_VALUE next", "Bearer [REDACTED:bearer]=[REDACTED:secret] next", 2),
            ("auth: Bearer\npassword=p@FAKE_VALUE", "auth: Bearer\n[REDACTED:bearer]=[REDACTED:secret]", 2),
            ("Bearer x/password=p!FAKE_VALUE'", "Bearer [REDACTED:bearer]=[REDACTED:secret]'", 2),
            ("Bearer n=1/password=p:FAKE_VALUE", "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            ("Bearer password==p,FAKE_VALUE", "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            ("Bearer access_token=FAKE_VALUE_0123 next", "Bearer [REDACTED:bearer]=[REDACTED:secret] next", 2),
            // A name in the rest of the value keeps its own value hidden.
            (
                r#"Bearer password=ab,token:"FAKE_VALUE_0123""#,
                "Bearer [REDACTED:bearer]=[REDACTED:secret][REDACTED:secret]",
                3,
            ),
            (r#"Bearer password=ab,token=\"FAKE_VALUE_0123\""#, "Bearer [REDACTED:bearer]=[REDACTED:secret]", 2),
            // Known limit, the same without `Bearer`: the value of a third name ends
            // after the one it starts in, and its end is kept.
            (
                r#"Bearer access_token=ab/password: 'abc token="V1'FAKETAIL""#,
                r#"Bearer [REDACTED:bearer]=[REDACTED:secret] [REDACTED:secret]FAKETAIL""#,
                3,
            ),
        ]);
    }

    #[test]
    fn a_token_that_ends_in_bearer_does_not_hide_the_token_after_it() {
        check(&[
            (
                "AUTH_TYPE=bearer\nAUTHORIZATION=Bearer FAKE_VALUE_0123",
                "AUTH_TYPE=bearer\n[REDACTED:bearer] [REDACTED:bearer]",
                2,
            ),
            (
                "AUTH_TYPE=bearer\nACCESS_TOKEN=Bearer FAKE_VALUE_0123",
                "AUTH_TYPE=bearer\n[REDACTED:bearer]=[REDACTED:secret] [REDACTED:bearer]",
                3,
            ),
            (
                "Bearer access_token=Bearer FAKE_VALUE_0123",
                "Bearer [REDACTED:bearer]=[REDACTED:secret] [REDACTED:bearer]",
                3,
            ),
            (
                "scheme: bearer\r\nauth-scheme=bearer FAKE_VALUE_0123\r\n",
                "scheme: bearer\r\n[REDACTED:bearer] [REDACTED:bearer]\r\n",
                2,
            ),
            ("a=Bearer b_c=Bearer d_e=Bearer FAKEFAKE1", "a=Bearer [REDACTED:bearer] [REDACTED:bearer] [REDACTED:bearer]", 3),
            (
                "Bearer access_token=bearer\n-=Bearer FAKEFAKE1",
                "Bearer [REDACTED:bearer]=[REDACTED:secret]\n[REDACTED:bearer] [REDACTED:bearer]",
                4,
            ),
            // Not the scheme word: only the end of another one.
            ("Bearer FAKEbearer next_word", "Bearer [REDACTED:bearer] next_word", 1),
        ]);
    }

    #[test]
    fn a_real_bearer_token_is_removed_with_its_padding_and_little_else() {
        check(&[
            ("Bearer FAKE.token.secret-0123 next", "Bearer [REDACTED:bearer] next", 1),
            ("Bearer RkFLRVZBTFVF= next", "Bearer [REDACTED:bearer] next", 1),
            ("Bearer FAKEtoken0== next", "Bearer [REDACTED:bearer] next", 1),
            ("Bearer FAKE_token=", "Bearer [REDACTED:bearer]", 1),
            ("Bearer FAKEtoken0==, next", "Bearer [REDACTED:bearer], next", 1),
            // Too short for a value, so it goes with the token.
            ("Bearer access_token=abc next", "Bearer [REDACTED:bearer] next", 1),
            (
                r#"{"Authorization": "Bearer FAKEFAKE1", "x": 1}"#,
                r#"{"Authorization": "Bearer [REDACTED:bearer]", "x": 1}"#,
                1,
            ),
            (
                r#"curl -H "Authorization: Bearer FAKEFAKE1" https://host/"#,
                r#"curl -H "Authorization: Bearer [REDACTED:bearer]" https://host/"#,
                1,
            ),
            // A separator after the token: the next word goes if it is long enough.
            ("Bearer FAKEFAKE1: 401 Unauthorized", "Bearer [REDACTED:bearer]: 401 Unauthorized", 1),
            ("Bearer FAKEFAKE1: Unauthorized", "Bearer [REDACTED:bearer]: [REDACTED:secret]", 2),
            // More than the token goes: the value can be on the next line, and the
            // quote after a token that ends like a name is read as an opening one.
            (
                "Bearer FAKEFAKE1:\nHost: example.org",
                "Bearer [REDACTED:bearer]:\n[REDACTED:secret] example.org",
                2,
            ),
            (
                "curl -H 'Authorization: Bearer FAKEtoken=' https://host/ -d 'x'",
                "curl -H 'Authorization: Bearer [REDACTED:bearer]=[REDACTED:secret]x'",
                2,
            ),
            // `bearer` is not followed by a blank here.
            (
                r#"{"token_type":"bearer","access_token":"FAKE_VALUE_0123"}"#,
                r#"{"token_type":[REDACTED:secret],"access_token":[REDACTED:secret]}"#,
                2,
            ),
            (
                r#""{\"token_type\":\"bearer\",\"access_token\":\"FAKE_VALUE_0123\"}""#,
                r#""{\"token_type\":[REDACTED:secret],\"access_token\":[REDACTED:secret]}""#,
                2,
            ),
            ("token_type=bearer&access_token=FAKE_VALUE_0123", "token_type=[REDACTED:secret]", 1),
        ]);
    }

    const AWS: &str = "AKIAIOSFODNN7EXAMPLE";
    const GITHUB: [&str; 2] =
        ["ghp_abcdefghijklmnopqrstuvwxyz0123456789", "github_pat_11ABCDEFG0123456789_abcdefghij"];
    /// Has the shape of an AWS secret access key.
    const AWS_SECRET: &str = "/FAKEsecret0FAKEsecret0FAKEsecret0FAKE+/";

    /// Checks each `(input, output, replacements)` row with every kind of key for
    /// `KEY`, and an AWS secret for `SECRET40`.
    fn check_keys(rows: &[(&str, &str, usize)]) {
        assert_eq!(AWS_SECRET.len(), 40);
        for (key, marker) in [
            (AWS, "[REDACTED:aws-key]"),
            (GITHUB[0], "[REDACTED:github-token]"),
            (GITHUB[1], "[REDACTED:github-token]"),
        ] {
            for &(text, expected, hits) in rows {
                let text = text.replace("KEY", key).replace("SECRET40", AWS_SECRET);
                let expected = expected.replace("KEY", marker).replace("SECRET40", AWS_SECRET);
                check(&[(&text, &expected, hits)]);
            }
        }
    }

    #[test]
    fn the_second_half_of_a_key_pair_is_replaced() {
        check_keys(&[
            ("KEY:fake_value_0123", "KEY:[REDACTED:secret]", 2),
            ("use KEY:fake_value_0123 here\nnext", "use KEY:[REDACTED:secret] here\nnext", 2),
            ("use KEY:fake_value_0123\r\nnext", "use KEY:[REDACTED:secret]\r\nnext", 2),
            ("KEY=fake_value_0123", "KEY=[REDACTED:secret]", 2),
            ("curl -u KEY:fake_value_0123 https://host/", "curl -u KEY:[REDACTED:secret] https://host/", 2),
            ("curl -u 'KEY:fake!value' https://host/", "curl -u 'KEY:[REDACTED:secret]' https://host/", 2),
            (r#"{"auth": "KEY:fake_value_0123"}"#, r#"{"auth": "KEY:[REDACTED:secret]"}"#, 2),
            (r#"curl -u KEY:"fake value" x"#, "curl -u KEY:[REDACTED:secret] x", 2),
            (r"KEY:\'fake value\' x", "KEY:[REDACTED:secret] x", 2),
            ("KEY:é_fake_é é", "KEY:[REDACTED:secret] é", 2),
            ("KEY:\"é\"", "KEY:\"é\"", 1),
            ("Bearer KEY:fake_value_0123", "Bearer KEY:[REDACTED:secret]", 2),
            // Only the user info of a URL goes, up to its last `@`.
            ("https://KEY:fake_value_0123@host/p x", "https://KEY:[REDACTED:secret]@host/p x", 2),
            ("https://KEY:p@FAKE@host:443/p", "https://KEY:[REDACTED:secret]@host:443/p", 2),
            ("https://KEY:12345@host/p", "https://KEY:[REDACTED:secret]@host/p", 2),
            ("https://KEY:@host/p", "https://KEY:@host/p", 1),
            ("KEY:p@fake", "KEY:[REDACTED:secret]", 2),
            // Several pairs, and pairs that hold other secrets.
            ("KEY:fake_1 KEY:fake_2", "KEY:[REDACTED:secret] KEY:[REDACTED:secret]", 4),
            ("KEY:fake_1,KEY:fake_2", "KEY:[REDACTED:secret]", 3),
            ("KEY:/a,KEY:fake_2", "KEY:[REDACTED:secret]", 3),
            ("KEY:KEY:fake_2", "KEY:KEY:[REDACTED:secret]", 3),
            (r#"KEY:password="fake value""#, "KEY:[REDACTED:secret]", 3),
            ("KEY:Bearer FAKEFAKE1", "KEY:[REDACTED:secret] [REDACTED:bearer]", 3),
            // Inside the value of a name, nothing changes.
            ("password=KEY:fake_value_0123", "password=[REDACTED:secret]", 2),
            // Digits only, but too many for a port.
            ("KEY:12345678", "KEY:[REDACTED:secret]", 2),
        ]);
    }

    #[test]
    fn an_aws_secret_is_replaced_after_any_separator() {
        check_keys(&[
            ("KEY:SECRET40", "KEY:[REDACTED:secret]", 2),
            ("KEY: SECRET40.", "KEY: [REDACTED:secret].", 2),
            ("KEY SECRET40", "KEY [REDACTED:secret]", 2),
            ("Access key ID,Secret\r\nKEY,SECRET40\r\n", "Access key ID,Secret\r\nKEY,[REDACTED:secret]\r\n", 2),
            (r#"client("KEY", "SECRET40")"#, r#"client("KEY", "[REDACTED:secret]")"#, 2),
            (r#"{"KEY": "SECRET40"}"#, r#"{"KEY": "[REDACTED:secret]"}"#, 2),
            ("| KEY | SECRET40 |", "| KEY | [REDACTED:secret] |", 2),
            // Longer or shorter text is something else, as is a commit id.
            ("KEY SECRET40x", "KEY SECRET40x", 1),
            ("KEY 0123456789abcdef0123456789abcdef01234567", "KEY 0123456789abcdef0123456789abcdef01234567", 1),
        ]);
    }

    #[test]
    fn ordinary_text_after_a_key_is_kept() {
        let rows = [
            "KEY: revoked yesterday",
            "KEY:\nrevoked yesterday",
            "KEY = revoked",
            "- KEY: first key\n- KEY: second key",
            "* **KEY**: first key",
            "KEY:443 refused",
            "KEY:12:5: unexpected",
            "(see KEY:1234:56)",
            "KEY:/usr/local/bin x",
            "KEY:./src/main.rs:12:5 x",
            "KEY:../src/main.rs",
            "KEY:~/notes.txt",
            "KEY:abc",
            "KEY:",
            "KEY: ",
            "KEY:é",
            "KEY, revoked",
            "KEY/20130524/us-east-1/s3",
            "https://KEY@host/path",
            r#"echo "KEY:"; echo "done""#,
            r#"["KEY:", "revoked"]"#,
            r#"{"KEY": "revoked key"}"#,
        ];
        for row in rows {
            check_keys(&[(row, row, row.matches("KEY").count())]);
        }
    }

    #[test]
    fn text_around_a_key_pair_never_breaks_the_second_pass() {
        const PARTS: [&str; 24] = [
            "", ":", "=", ": ", ",", "\"", "'", "\\\"", "\\", "@", "é", "\u{1f511}", "\n", "://", "/", "12", "abcd", "fake_é_1",
            "[REDACTED:", "[REDACTED:secret]", "[REDACTED:é", "bearer ", AWS, AWS_SECRET,
        ];
        for a in PARTS {
            for b in PARTS {
                for c in PARTS {
                    for text in [format!("{AWS}{a}{b}{c}"), format!("{a}{AWS}{b}{c}"), format!("{a}://{AWS}:{b}{c}")] {
                        let (once, hits) = clean(&text);
                        assert_eq!(hits > 0, once != text, "{text}");
                        assert_eq!(clean(&once), (once.clone(), 0), "{text}");
                    }
                }
            }
        }
    }

    #[test]
    fn separators_inside_a_value_do_not_split_it() {
        check(&[
            ("password=ab:cd=ef next", "password=[REDACTED:secret] next", 1),
            ("password=a,b=c next", "password=[REDACTED:secret] next", 1),
            ("password=\"ab: token: cd\" next", "password=[REDACTED:secret] next", 1),
            ("token=RkFLRVZBTFVF== next", "token=[REDACTED:secret] next", 1),
            ("token=abcd,secret=FAKE_VALUE_0123 next", "token=[REDACTED:secret] next", 1),
            (
                "token_url=https://bob:FAKEPASS@host/p?token=abcd&x=1 next",
                "token_url=[REDACTED:secret] next",
                1,
            ),
            ("https://host/?token=abcd&secret=efgh next", "https://host/?token=[REDACTED:secret] next", 1),
            ("https://bob:FAKEPASS@host/ next", "https://bob:FAKEPASS@host/ next", 0),
            ("secret: tokens: 5", "secret: [REDACTED:secret] 5", 1),
        ]);
    }

    #[test]
    fn quoted_values_replaced_only_in_part_are_replaced_whole() {
        for (text, expected, hits) in [
            (
                r#"{"password": "FAKEHEAD AKIAIOSFODNN7EXAMPLE FAKETAIL"}"#,
                r#"{"password": [REDACTED:secret]}"#,
                2,
            ),
            (
                r#"{"aws_access_key": "AKIAIOSFODNN7EXAMPLE:FAKE_SECOND_HALF"}"#,
                r#"{"aws_access_key": [REDACTED:secret]}"#,
                2,
            ),
            (
                r#"{"token": "AKIAIOSFODNN7EXAMPLE AKIAIOSFODNN7EXAMPLE"}"#,
                r#"{"token": [REDACTED:secret]}"#,
                3,
            ),
            (r#"{"auth_token": "Bearer FAKEFAKE1:FAKETAIL"}"#, r#"{"auth_token": [REDACTED:secret]}"#, 2),
            // Nothing is left to hide in these.
            (r#"{"auth_token": "Bearer FAKEFAKE1"}"#, r#"{"auth_token": "Bearer [REDACTED:bearer]"}"#, 1),
            (r#""{\"token\": \"bearer FAKEFAKE1\"}""#, r#""{\"token\": \"bearer [REDACTED:bearer]\"}""#, 1),
        ] {
            assert_eq!(clean(text), (expected.into(), hits), "{text}");
            assert_eq!(clean(expected), (expected.into(), 0), "second pass: {text}");
        }
    }

    #[test]
    fn quoted_values_already_replaced_are_not_counted_again() {
        let (once, n) = clean(r#"{"token": "AKIAIOSFODNN7EXAMPLE", "password": "FAKE_VALUE_0123"}"#);
        assert_eq!(once, r#"{"token": "[REDACTED:aws-key]", "password": [REDACTED:secret]}"#);
        assert_eq!(n, 2);
        assert_eq!(clean(&once), (once.clone(), 0));
    }

    #[test]
    fn short_assignment_values_are_left_alone() {
        assert_eq!(clean("password=abc"), ("password=abc".into(), 0));
    }

    #[test]
    fn multiline_private_keys_are_replaced_as_one_block() {
        let text = "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEow\nIBAAKC\n-----END RSA PRIVATE KEY-----\nafter";
        let (out, n) = clean(text);
        assert_eq!(out, "before\n[REDACTED:private-key]\nafter");
        assert_eq!(n, 1);
    }

    #[test]
    fn truncated_private_keys_are_replaced_to_the_end() {
        let (out, n) = clean("x\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1r");
        assert_eq!(out, "x\n[REDACTED:private-key]");
        assert_eq!(n, 1);
    }

    #[test]
    fn redaction_is_idempotent() {
        let (once, _) = clean("password=hunter22hunter AKIAIOSFODNN7EXAMPLE");
        let (twice, n) = clean(&once);
        assert_eq!(once, twice);
        assert_eq!(n, 0);
    }
}
