//! Pattern-based redaction of text that leaves the machine for an AI provider.
//!
//! This is a bounded safety net, not a guarantee: it recognises a fixed set of
//! well-known secret shapes (private keys, AWS access key ids, GitHub tokens,
//! `Bearer` tokens, `password=`-style assignments, the second half of a key
//! pair such as `AKIA...:<secret>`, passwords in a URL, `Basic` credentials,
//! cookies, tokens with the prefix of a vendor, `.netrc` and `.pgpass`, and passwords
//! in the options of `mysql`, `curl`, `sshpass` and `wget`). Secrets in any other form
//! pass through unchanged, and an assignment whose value is shorter than four
//! characters is left alone to avoid rewriting ordinary prose such as `tokens: 5`.
//!
//! Implemented as a zero-dependency linear scanner so no `regex` DFA engine or
//! heap tables are needed in the binary.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::terminal::regex_lite::find_literal_cs;

type RedactPass = fn(&str) -> Option<(String, usize)>;
/// Start and end of a name.
type NameSpan = (usize, usize);
/// Start and end of what is replaced, and the name of it if it can be code.
type Replacement = (usize, usize, Option<NameSpan>);

const BEARER_MARKER: &str = "[REDACTED:bearer]";
const SECRET_MARKER: &str = "[REDACTED:secret]";
/// Rules 9 to 12 leave this for a value that looks like a line of a private key, so that
/// [`holds_key_line`] still knows its text by it.
const LONG_MARKER: &str = "[REDACTED:long-secret]";
const AWS_MARKER: &str = "[REDACTED:aws-key]";
const GITHUB_MARKER: &str = "[REDACTED:github-token]";

/// Length of an AWS secret access key.
const AWS_SECRET_LEN: usize = 40;
/// Longest name looked for between an AWS secret access key and its key id.
const MAX_PAIR_NAME: usize = 64;

/// `text` with every recognised secret replaced by `[REDACTED:kind]`, and how
/// many replacements were made. Unchanged text is returned without copying. Ordinary
/// code after a secret name comes back at the end (`is_code_value`).
pub fn redact(text: &str) -> (Cow<'_, str>, usize) {
    let (out, count) = redact_all_but_last_forms(text);
    run_passes(out, count, &[redact_last_forms])
}

fn redact_all_but_last_forms(text: &str) -> (Cow<'_, str>, usize) {
    let unmarked = break_code_markers(text);
    let (out, count) = redact_most(&unmarked);
    let (out, count) = run_passes(out, count, &[redact_annotated_and_emphasized]);
    let (out, count) = match redact_members(&out, &unmarked) {
        Some((out, hits)) => (Cow::Owned(out), count + hits),
        None => (out, count),
    };
    match run_passes(out, count, &[redact_lines_below, redact_literal_lines_below, redact_typed_strings, redact_known_forms]) {
        (_, 0) => (Cow::Borrowed(text), 0),
        (out, count) => (Cow::Owned(restore_code(extend_passphrases(out, &unmarked)).into_owned()), count),
    }
}

/// [`redact`] without rule 8, for text that is redacted in more than one form. That rule
/// comes last, as [`redact_rest`]: a value it removes can hold what others look for.
///
/// What this, [`redact_first`] and [`redact_rest`] return still has ordinary code behind
/// markers. [`break_code_markers`] comes before them, [`restore_code`] after all forms: the
/// quote in `&'static str` could else pair with another one in the next form, and what one
/// rule takes for code can be a part of the value of another.
pub fn redact_most(text: &str) -> (Cow<'_, str>, usize) {
    let (out, count) = redact_first(text);
    run_passes(out, count, &[redact_other_assignments])
}

/// Rule 8 alone. The text can hold code markers, see [`redact_most`].
pub fn redact_rest(text: &str) -> (Cow<'_, str>, usize) {
    run_passes(Cow::Borrowed(text), 0, &[redact_annotated_and_emphasized])
}

fn run_passes<'a>(mut text: Cow<'a, str>, mut count: usize, passes: &[RedactPass]) -> (Cow<'a, str>, usize) {
    for pass in passes {
        if let Some((replaced, hits)) = pass(&text) {
            count += hits;
            text = Cow::Owned(replaced);
        }
    }
    (text, count)
}

/// [`redact_most`] without rule 7, for the same reason: what that removes can be the start
/// of a longer value in the next form. The text can hold code markers too.
pub fn redact_first(text: &str) -> (Cow<'_, str>, usize) {
    let passes: [RedactPass; 6] = [
        redact_private_keys,
        redact_aws_keys,
        redact_github_tokens,
        redact_bearer_tokens,
        redact_assignments,
        redact_key_pairs,
    ];
    run_passes(Cow::Borrowed(text), 0, &passes)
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

/// What replaces a private key.
pub const KEY_MARKER: &str = "[REDACTED:private-key]";
const KEY_BEGIN: &[u8] = b"-----BEGIN ";
const KEY_END: &[u8] = b"-----END ";

/// Start and end of the first `<marker>[A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----` at or after
/// `from`. PGP writes `BLOCK`.
fn find_key_marker(bytes: &[u8], from: usize, marker: &[u8]) -> Option<(usize, usize)> {
    const NAMES: [&[u8]; 2] = [b"PRIVATE KEY", b"PRIVATE KEY BLOCK"];
    const DASHES: &[u8] = b"-----";

    let mut pos = from;
    #[cfg(test)]
    crate::test_cost::charge(1);
    while let Some(off) = find_literal_cs(&bytes[pos..], marker) {
        #[cfg(test)]
        crate::test_cost::charge(off + marker.len());
        let start = pos + off;
        let label_start = start + marker.len();
        let label_len = bytes[label_start..]
            .iter()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b' ')
            .count();
        let label_end = label_start + label_len;
        let label = &bytes[label_start..label_end];
        if NAMES.iter().any(|name| label.ends_with(name)) && bytes[label_end..].starts_with(DASHES) {
            return Some((start, label_end + DASHES.len()));
        }
        pos = label_end;
    }
    #[cfg(test)]
    crate::test_cost::charge(bytes.len() - pos);
    None
}

/// Terminal `output` with a start for every private key that lacks one: when no
/// `BEGIN` marker stands between the previous key and an `END` marker, all that is
/// between them is replaced by one, so that [`redact`] sees a whole key.
///
/// Meant for terminal output only, which can begin in the middle of a key. In other
/// text an `END` marker may just be mentioned, and what comes before it is lost.
pub fn restore_key_start(output: &str) -> Cow<'_, str> {
    let bytes = output.as_bytes();
    let mut out = String::new();
    let mut last_copy = 0;
    // End of the previous key.
    let mut pos = 0;
    let mut begin = find_key_marker(bytes, 0, KEY_BEGIN);

    while let Some((end, mut key_end)) = find_key_marker(bytes, pos, KEY_END) {
        // Searched again only once it is passed, which keeps this linear.
        if begin.is_some_and(|(start, _)| start < pos) {
            begin = find_key_marker(bytes, pos, KEY_BEGIN);
        }
        if let Some((_, body_start)) = begin.filter(|&(start, _)| start < end) {
            if end < body_start {
                // It shares its dashes with the start, so `redact` takes a later one.
                let Some((_, later)) = find_key_marker(bytes, body_start, KEY_END) else { break };
                key_end = later;
            }
        } else {
            out.push_str(&output[last_copy..pos]);
            if pos > 0 && output[pos..end].contains('\n') {
                out.push('\n');
            }
            out.push_str("-----BEGIN PRIVATE KEY-----\n");
            last_copy = end;
        }
        pos = key_end;
    }

    if out.is_empty() {
        return Cow::Borrowed(output);
    }
    out.push_str(&output[last_copy..]);
    Cow::Owned(out)
}

/// Rule 1: `<BEGIN>.*?(?:<END>|\z)`, with the markers of [`find_key_marker`].
fn redact_private_keys(text: &str) -> Option<(String, usize)> {
    replace_private_keys(text, true)
}

/// `text` with only those private keys replaced that have an end marker.
pub fn redact_closed_keys(text: &str) -> Cow<'_, str> {
    replace_private_keys(text, false).map_or(Cow::Borrowed(text), |(clean, _)| Cow::Owned(clean))
}

/// Start of the first `BEGIN` marker of a private key in `text`.
pub fn private_key_start(text: &str) -> Option<usize> {
    find_key_marker(text.as_bytes(), 0, KEY_BEGIN).map(|(start, _)| start)
}

/// Whether `text` holds a line that looks like the body of a private key, or held one that rule
/// 9 has hidden: a long run of base64 with upper case, lower case and a digit. Few slashes tell
/// it from a path.
pub fn holds_key_line(text: &str) -> bool {
    // PEM has 64 characters on a line and OpenSSH 70, some of which can be cut off.
    const MIN_LEN: usize = 40;
    // One character in 64 of base64 is a slash.
    const MIN_CHARS_PER_SLASH: usize = 8;
    text.contains(LONG_MARKER) || text.as_bytes().split(|&b| !is_aws_secret_byte(b)).any(|run| {
        run.len() >= MIN_LEN
            && has_mixed_characters(run)
            && run.iter().filter(|&&b| b == b'/').count() <= run.len() / MIN_CHARS_PER_SLASH
    })
}

/// Text with a marker in it is replaced like any other: this rule runs first, so the
/// marker is from an earlier call and says nothing about the key around it.
fn replace_private_keys(text: &str, with_open: bool) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut pos = 0;
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;

    while let Some((start, body_start)) = find_key_marker(bytes, pos, KEY_BEGIN) {
        // Up to the end marker, or to the end of the text without one.
        let match_end = match find_key_marker(bytes, body_start, KEY_END) {
            Some((_, end)) => end,
            None if with_open => bytes.len(),
            None => break,
        };
        let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
        buf.push_str(&text[last_copy..start]);
        buf.push_str(KEY_MARKER);
        last_copy = match_end;
        hits += 1;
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

/// Rule 5: `(?i)\b([A-Za-z0-9_.-]*(?:password|passwd|passphrase|secret|token|api[_-]?key|access[_-]?key)[A-Za-z0-9_.-]*\s*[=:]\s*)("[^"\n]{4,}"|'[^'\n]{4,}'|[^\s"']{4,})`
///
/// A quoted name, as in JSON, matches with a quoted value:
/// `(?i)(?<q>\\?["'])<name>\k<q>\s*[=:]\s*<value>`, where `<value>` is quoted
/// with `"` or `'` and escaped like the name (`\"` is JSON inside a shell string).
/// A bare value must look generated: `null`, `true` and numbers are not secrets,
/// and taking `{password:` as the value of `"secret"` would leave the nested one.
///
/// The regex does not know every form of a value. `long_value` finds the others,
/// and only adds to what the regex removes.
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
///
/// A line that ends in a name (`Secrets:`) takes the first word of a line below for its
/// value. That can be a name with a value of its own, which rules 7 and 8 no longer see
/// once a marker stands there, so their values are looked for here as well (`is_cut`).
///
/// `is_code_value` names the bare values that stay. They get a marker too, one that
/// [`restore_code`] turns back.
fn redact_assignments(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut spans: Vec<Replacement> = Vec::new();
    let mut i = 0;
    // End of the last value of an unquoted name. A name before it is part of that
    // value, and only counts when its own value starts at or after this. It never
    // moves this: a name inside its value can have a longer one (`token` in
    // `secret: password: 'abc token="..." x"`), whose end would then be kept.
    let mut resume = 0;
    // The same for markers, apart from `resume` so that they never move it.
    let mut marker_resume = 0;
    // End of the last long value. No value is read twice, which keeps the scan linear.
    let mut read_end = 0;
    // The same for the values that rules 7 and 8 know.
    let mut other_end = 0;

    while i < bytes.len() {
        let is_marker = bytes[i..].starts_with(BEARER_MARKER.as_bytes());
        if is_marker || at_word_start(bytes, i) && is_ident_char(bytes[i]) {
            let key_start = i;
            let key_end = if is_marker {
                i + BEARER_MARKER.len()
            } else {
                bytes[i..].iter().position(|&b| !is_ident_char(b)).map_or(bytes.len(), |len| i + len)
            };
            let replaced_end = spans.last().map_or(0, |&(_, end, _)| end);
            if is_marker || has_secret_keyword(&bytes[key_start..key_end]) {
                let first_unread = read_end.max(if is_marker { marker_resume } else { resume });
                let resume = if is_marker { &mut marker_resume } else { &mut resume };
                let mut replace = |start: usize, end: usize, name: Option<NameSpan>| {
                    let last_copy = spans.last().map_or(0, |&(_, end, _)| end);
                    // Rule 6 does not see a key id that goes with the value.
                    let has_key = start >= last_copy && text[start..end].contains(AWS_MARKER);
                    let before = if has_key { aws_secret_before(bytes, last_copy, start) } else { None };
                    let after = aws_secret_after_value(bytes, start, end);
                    for (start, end) in before.into_iter().chain([(start, end)]).chain(after) {
                        add_replacement(&mut spans, (start, end, name));
                    }
                };
                let quoted_name = quoted_name_value_start(bytes, key_start, key_end, is_marker);
                if let Some(start) = quoted_name
                    && let Some(end) = quoted_value_end(text, start, bytes[start] == b'\\')
                    && !is_replaced(&text[start..end])
                {
                    replace(start, end, None);
                }
                // Comparing with `resume` before parsing keeps the scan linear: names in
                // one long value would each parse it to its end. The end of that value
                // can still be the opening quote of the next one: in
                // `"token:"; password="..."` it pairs with the quote after `token:`.
                let name = (!is_marker && quoted_name.is_none()).then_some((key_start, key_end));
                if let Some(start) = assigned_value_start(bytes, key_end)
                    && start + opening_quote_len(&bytes[start..]) >= *resume
                {
                    let (plain_end, full_end) = unquoted_name_value_ends(text, start);
                    if let Some(end) = full_end
                        && !is_replaced(&text[start..end])
                        && !opens_lines_below(bytes, (key_start, key_end), replaced_end, start, end)
                    {
                        replace(start, end, name);
                    }
                    if key_start >= *resume {
                        *resume = plain_end.unwrap_or(*resume);
                    }
                }
                let value = quoted_name.map(|start| (start, true)).or_else(|| value_start(bytes, key_start, key_end));
                if let Some((start, is_loose)) = value
                    && start >= first_unread
                    && let Some((start, end, value_read_end)) = long_value(text, key_start, start, is_loose)
                {
                    read_end = value_read_end;
                    if !is_replaced(&text[start..end]) {
                        replace(start, end, name);
                    }
                }
            }
            if is_cut(bytes, key_start, key_end, replaced_end) {
                // The rest of a word that is replaced already goes with it. Not reading it for
                // each name in it keeps the scan linear.
                let first_unread = spans.last().map_or(0, |&(_, end, _)| end).max(other_end);
                let value = other_name_value(text, key_start, key_end, first_unread)
                    .or_else(|| annotated_or_emphasized_value(text, key_start, key_end, first_unread));
                if let Some((start, end)) = value {
                    other_end = end;
                    add_cut_value(text, &mut spans, start, end);
                }
            }
            i = key_end;
        } else {
            i += 1;
        }
    }

    replace_all(text, &spans)
}

/// Whether the marker that ends at `replaced_end` hides the name at `key_start..key_end` from
/// rules 7 and 8: it stands for the name too, for the first word of it (`access key`) or for
/// the call that sets it (`setenv("token", ...)`).
fn is_cut(bytes: &[u8], key_start: usize, key_end: usize, replaced_end: usize) -> bool {
    if key_start < replaced_end {
        return true;
    }
    if replaced_end == 0 {
        return false;
    }
    if is_spaced_key(bytes, key_start, key_end) {
        return key_start == replaced_end + 1;
    }
    let quote = opening_quote_len(&bytes[key_end..]);
    quote > 0
        && bytes[..key_start].strip_suffix(&bytes[key_end..key_end + quote]).is_some_and(|before| {
            has_secret_keyword(&bytes[key_start..key_end])
                && is_setter_argument(before)
                && before.trim_ascii_end().len() <= replaced_end
        })
}

/// Adds the value of a name that `is_cut`. Rule 6 still has to see a key id in it, since a
/// secret can stand beside that. The start of a call or an index before a string
/// (`os.environ["TOKEN"]`) is no value.
fn add_cut_value(text: &str, spans: &mut Vec<Replacement>, start: usize, end: usize) {
    let end = readable_from(text, start, end).unwrap_or(end);
    let value = &text[start..end];
    let is_quoted_next = text[end..].starts_with(['"', '\'']);
    if !is_long_enough(value.as_bytes())
        || is_replaced(value)
        || value.contains(AWS_MARKER)
        || is_quoted_next && value.trim_end_matches('\\').ends_with(['(', '['])
    {
        return;
    }
    add_replacement(spans, (start, end, None));
    if let Some((start, end)) = aws_secret_after_value(text.as_bytes(), start, end) {
        add_replacement(spans, (start, end, None));
    }
}

/// Where the value at `start..end` has to stay readable for another rule or for the decoded
/// text: at a name whose own value stands behind it, or at an encoded line break behind the
/// value. All of it stays if its end belongs to such a name: `O'Brien, cfg['token'] = ...`.
fn readable_from(text: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let word_len = |at: usize| bytes[at..].iter().take_while(|&&b| is_ident_char(b)).count();
    let is_name = |at: usize, len: usize| has_secret_keyword(&bytes[at..at + len]) || is_spaced_key(bytes, at, at + len);
    let next = end + bytes[end..].iter().take_while(|b| matches!(b, b'"' | b'\'' | b'\\')).count();
    let next_len = word_len(next);
    if is_name(next, next_len) && open_value_start(bytes, next + next_len).is_some() {
        return Some(start);
    }
    let mut at = start;
    if opening_quote_len(&bytes[start..]) > 0 || bytes[start] == b'`' {
        // The `'` of a lifetime opens no string, nor does an apostrophe. A letter before it
        // can only be the prefix of a string: `b'...'`.
        let is_lifetime = text[..start].ends_with('&') && text[start..].starts_with("'static");
        let is_prefix = |b: &u8| matches!(b.to_ascii_lowercase(), b'b' | b'c' | b'f' | b'r' | b'u');
        if is_lifetime || bytes[..start].last().is_some_and(|b| b.is_ascii_alphabetic() && !is_prefix(b)) {
            return Some(start);
        }
        while at < end {
            let len = word_len(at);
            let goes_on = |value: usize| value + opening_quote_len(&bytes[value..]) >= end;
            if is_name(at, len)
                && (open_value_start(bytes, at + len).is_some_and(goes_on)
                    || annotated_value_start(text, at + len).is_some_and(goes_on))
            {
                return Some(start);
            }
            at += len.max(1);
        }
        return None;
    }
    while let Some(len) = line_break_len(bytes, at).filter(|len| at + len <= end) {
        at += len;
    }
    while at < end {
        if is_line_break(bytes, at) {
            return Some(at);
        }
        let len = word_len(at).min(end - at);
        let word = &bytes[at..at + len];
        let is_spaced = is_one_of(word, &["api", "access", "secret"])
            && bytes.get(at + len..at + len + 4).is_some_and(|key| key.eq_ignore_ascii_case(b" key"));
        if word.eq_ignore_ascii_case(b"bearer")
            || has_secret_keyword(word) && open_value_start(bytes, at + len).is_some()
            || is_spaced
        {
            return Some(at);
        }
        at += len.max(1);
    }
    None
}

/// Start of what stands behind the `:` or `=` after a name that ends at `at`. Quotes, a
/// bracket, the marks of Markdown and line breaks, encoded or not, can stand on both sides.
fn open_value_start(bytes: &[u8], at: usize) -> Option<usize> {
    let skip = |mut at: usize, others: &[u8]| {
        while let Some(b) = bytes.get(at) {
            at += match line_break_len(bytes, at) {
                Some(len) => len,
                None if b.is_ascii_whitespace() || others.contains(b) => 1,
                None => break,
            };
        }
        at
    };
    let separator = skip(at, b"\"'\\]*`");
    // After a comma in a call that sets the name.
    let is_argument = bytes.get(separator) == Some(&b',') && matches!(bytes[separator - 1], b'"' | b'\'');
    let is_open = is_argument || matches!(bytes.get(separator), Some(b':' | b'='));
    let start = if is_open { skip(separator + 1, b"*>=") } else { separator };
    #[cfg(test)]
    crate::test_cost::charge(start - at);
    is_open.then_some(start)
}

/// Whether `value` holds a value of at least four characters, not counting the encoded line
/// breaks before it.
fn is_long_enough(value: &[u8]) -> bool {
    let mut start = 0;
    while let Some(len) = line_break_len(value, start) {
        start += len;
    }
    let value_below = &value[start..];
    value_below.len() >= 4
        && value_below.iter().any(|b| b.is_ascii_alphanumeric() || !b.is_ascii())
}

/// Adds a replacement to `spans`, which are in order. It becomes one with all it overlaps:
/// it can end after them, and also start before them. One that it does not reach stays
/// apart, since text between the two is not a part of either.
fn add_replacement(spans: &mut Vec<Replacement>, (mut start, mut end, mut name): Replacement) {
    let later = spans.iter().rev().take_while(|&&(later_start, ..)| later_start >= end).count();
    #[cfg(test)]
    crate::test_cost::charge(later);
    let later = spans.split_off(spans.len() - later);
    while let Some((last_start, last_end, last_name)) = spans.pop_if(|&mut (_, last_end, _)| start < last_end) {
        if last_start <= start {
            (start, name) = (last_start, last_name);
        }
        end = end.max(last_end);
    }
    spans.push((start, end, name));
    spans.extend(later);
}

/// `text` with a marker for each of `spans`, and how many of them were no code.
fn replace_all(text: &str, spans: &[Replacement]) -> Option<(String, usize)> {
    if spans.is_empty() {
        return None;
    }
    let mut hits = 0;
    let out = replace_spans(text, spans, |out, (start, end, name)| {
        if name.is_some_and(|name| is_code_value(text, name, start, end)) {
            push_code_marker(out, &text[start..end]);
        } else {
            out.push_str(value_marker(&text[start..end]));
            hits += 1;
        }
    });
    Some((out, hits))
}

/// `text` with what `push_marker` adds for each of `spans` in its place.
fn replace_spans(text: &str, spans: &[Replacement], mut push_marker: impl FnMut(&mut String, Replacement)) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_copy = 0;
    for &(start, end, name) in spans {
        let (start, end) = whole_chars(text, start, end);
        debug_assert!(start >= last_copy, "the ranges of a rule overlap or are not in order");
        let start = start.max(last_copy);
        let end = end.max(start);
        out.push_str(&text[last_copy..start]);
        push_marker(&mut out, (start, end, name));
        last_copy = end;
    }
    out.push_str(&text[last_copy..]);
    out
}

/// `start..end`, which a rule has computed, or the whole characters around it. A fault in a rule
/// must neither end the app, as a slice inside a character does, nor show a secret.
fn whole_chars(text: &str, start: usize, end: usize) -> (usize, usize) {
    let range = widened(text, start, end);
    debug_assert_eq!(range, (start, end), "a rule returned a range that is not whole characters");
    range
}

fn widened(text: &str, start: usize, end: usize) -> (usize, usize) {
    (text.floor_char_boundary(start.min(end)), text.ceil_char_boundary(start.max(end)))
}

/// Stands for a bare value that is ordinary code while the rules run: to them it is a
/// value that was replaced. The letters after it are the text, two for each byte.
const CODE_MARKER: &str = "[REDACTED:keep-";

fn push_code_marker(out: &mut String, code: &str) {
    out.push_str(CODE_MARKER);
    for b in code.bytes() {
        out.push(char::from(b'a' + b / 16));
        out.push(char::from(b'a' + b % 16));
    }
    out.push(']');
}

/// `text` without the markers of code that were typed: they become unknown ones.
pub fn break_code_markers(text: &str) -> Cow<'_, str> {
    if text.contains(CODE_MARKER) { Cow::Owned(text.replace(CODE_MARKER, "[REDACTED:kept-")) } else { Cow::Borrowed(text) }
}

/// `text` with the code that the rules put behind markers.
pub fn restore_code(text: Cow<'_, str>) -> Cow<'_, str> {
    let mut parts = text.split(CODE_MARKER);
    let mut out = parts.next().unwrap_or_default().to_string();
    if out.len() == text.len() {
        return text;
    }
    for part in parts {
        let code = part.split_once(']').and_then(|(letters, rest)| Some((decode_code(letters)?, rest)));
        if let Some((code, rest)) = code {
            out.push_str(&code);
            out.push_str(rest);
        } else {
            out.push_str(CODE_MARKER);
            out.push_str(part);
        }
    }
    Cow::Owned(out)
}

fn decode_code(letters: &str) -> Option<String> {
    let (pairs, rest) = letters.as_bytes().as_chunks::<2>();
    let half = |b: u8| b.checked_sub(b'a').filter(|half| *half < 16);
    let bytes: Option<Vec<u8>> = pairs.iter().map(|&[high, low]| Some(half(high)? * 16 + half(low)?)).collect();
    // A typed marker can still come out of an escape: no quote or control character does.
    String::from_utf8(bytes?)
        .ok()
        .filter(|code| rest.is_empty() && code.bytes().all(|b| matches!(b, b' '..=b'~') && !matches!(b, b'"' | b'\\')))
}

/// Rule 6: the second half of a pair whose first half rule 2 or 3 replaced, as in
/// `curl -u AKIA...:<secret>` or `https://ghp_...:<secret>@host`. An AWS secret
/// access key can also stand before its key id.
///
/// It runs after rule 5: before it, it could take a name, as in
/// `AKIA...:password="..."`, and leave the value of that name.
fn redact_key_pairs(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut last_copy = 0;
    let mut hits = 0;
    let mut pos = 0;
    // End of the previous key and of its second half.
    let mut previous_end = 0;

    while let Some(off) = find_literal_cs(&bytes[pos..], b"[REDACTED:") {
        let key_start = pos + off;
        let Some(marker) = [AWS_MARKER, GITHUB_MARKER].into_iter().find(|m| text[key_start..].starts_with(m)) else {
            pos = key_start + 1;
            continue;
        };
        let key_end = key_start + marker.len();
        let before = if marker == AWS_MARKER { aws_secret_before(bytes, previous_end, key_start) } else { None };
        let after = joined_value(text, key_start, key_end).or_else(|| aws_secret_after(bytes, key_end));
        pos = key_end;
        for (start, end) in before.into_iter().chain(after) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[last_copy..start]);
            buf.push_str(SECRET_MARKER);
            last_copy = end;
            hits += 1;
            pos = pos.max(end);
        }
        previous_end = pos;
    }

    out.map(|mut buf| {
        buf.push_str(&text[last_copy..]);
        (buf, hits)
    })
}

/// The value joined to the key at `key_start..key_end` by `:`, `=` or the `%3A` of a
/// URL without a blank, which would be prose. A bare one ends like that of rule 5, or
/// before the host of a URL, and after `%3A` at the next parameter or encoded line
/// break. Ports, line numbers and paths are kept.
fn joined_value(text: &str, key_start: usize, key_end: usize) -> Option<(usize, usize)> {
    let (text, start) = match text.as_bytes()[key_end..] {
        [b':' | b'=', ..] => (text, key_end + 1),
        [b'%', b'3', b'A' | b'a', ..] => {
            let start = key_end + b"%3A".len();
            // Before the scan, or a long run of such pairs would be read for each of them.
            if marker_len(&text[start..]).is_some() {
                return None;
            }
            let bytes = text.as_bytes();
            // A URL has no backslash of its own, so an encoded line break is a real one.
            let is_end = |&at: &usize| {
                bytes[at].is_ascii_whitespace() || matches!(bytes[at], b'&' | b'"' | b'\'') || is_line_break(bytes, at)
            };
            let len = (start..bytes.len()).find(is_end).unwrap_or(bytes.len()) - start;
            #[cfg(test)]
            crate::test_cost::charge(len + 1);
            (&text[..start + len], start)
        }
        _ => return None,
    };
    let bytes = text.as_bytes();
    let quote = opening_quote_len(&bytes[start..]);
    if quote > 0 {
        // The quote can also close a string: `"AKIA...:", "x"`.
        let opens = quote_opens(&text[start + quote..], false);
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
    let is_path = ["/", "./", "../", "~/"].iter().any(|p| value.starts_with(p))
        && !value.contains("[REDACTED:")
        && !starts_with_aws_secret(value.as_bytes());
    (!is_path && !is_position(value)).then_some((start, end))
}

/// Rule 7: names that rule 5 does not know: with a space (`API key: ...`), as an index
/// (`config['password'] = ...`) or as the argument of a call that sets a value
/// (`define('DB_PASSWORD', ...)`). Only a value that is quoted or looks generated goes.
/// It also takes the strings in triple quotes after any name.
///
/// It runs after all others but rule 8, so it only adds to what they remove: a value here
/// can hold a name or a key id that they would no longer see.
fn redact_other_assignments(text: &str) -> Option<(String, usize)> {
    replace_named_values(text, |key_start, key_end| other_name_value(text, key_start, key_end, 0))
}

/// The value that rule 7 replaces after the name at `key_start..key_end`, if it starts at
/// or after `first_unread`.
fn other_name_value(text: &str, key_start: usize, key_end: usize, first_unread: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if is_spaced_key(bytes, key_start, key_end) {
        return spaced_name_value(text, key_start, key_end, first_unread);
    }
    if !has_secret_keyword(&bytes[key_start..key_end]) {
        return None;
    }
    set_name_value_start(bytes, key_start, key_end)
        .filter(|&start| start >= first_unread)
        .and_then(|start| other_value(text, key_start, start))
        .or_else(|| triple_quoted_value(text, key_start, key_end, first_unread))
}

/// Rule 8: the values after a type annotation (`password: str = ...`) or a name in bold
/// (`**password:** ...`). It comes after rule 7, since a value here can hold a name that
/// rule 7 has to see.
fn redact_annotated_and_emphasized(text: &str) -> Option<(String, usize)> {
    replace_named_values(text, |key_start, key_end| annotated_or_emphasized_value(text, key_start, key_end, 0))
}

/// The value that rule 8 replaces after the name at `key_start..key_end`, if it starts at
/// or after `first_unread`.
fn annotated_or_emphasized_value(
    text: &str,
    key_start: usize,
    key_end: usize,
    first_unread: usize,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let is_spaced = is_spaced_key(bytes, key_start, key_end);
    if !is_spaced && !has_secret_keyword(&bytes[key_start..key_end]) {
        return None;
    }
    let (start, end) = annotated_value_start(text, key_end)
        .filter(|&start| !is_spaced && start >= first_unread)
        // Below a heading (`first_unread`) a YAML block can hold names of its own.
        .filter(|&start| first_unread == 0 || !matches!(bytes.get(start), Some(b'|' | b'>')))
        .and_then(|start| other_value(text, key_start, start))
        .or_else(|| emphasized_name_value(text, key_start, key_end, first_unread))?;
    if is_spaced && is_address(&text[start..end]) {
        return None;
    }
    // Another name in the value stays readable if its own value is gone.
    let end = if is_bare(bytes, start) { replaced_name_start(text, start, end).unwrap_or(end) } else { end };
    (end > start).then_some((start, end))
}

/// Rule 9: what the others leave below a line that holds only a secret name and `:`, as in the
/// YAML of Helm: the value of each member, whatever its name, and list items that look
/// generated. Also the strings of a list that starts with a comment.
///
/// It runs last and only adds to what they remove: it keeps quotes and skips a value in which
/// another rule finds something (`is_inert`). Rule 5 takes the name of the first member for the
/// value of the heading. Whether the value of the member is a secret depends on its name, which
/// only `original` still has: the text before any rule.
fn redact_members(text: &str, original: &str) -> Option<(String, usize)> {
    let mut spans: Vec<Replacement> = Vec::new();
    // Read once, when a first member needs it.
    let mut names = None;
    // Column of the name that the lines are below.
    let mut heading = None;
    // End of the last string in a list. A list or a member that starts in one is none.
    let mut list_end = 0;
    // How far the strings of lists have been looked for. No text is read twice, which keeps
    // the scan linear.
    let mut read_end = 0;
    // Whether the line above ends in a value that rule 5 takes for a name when a chat is
    // compacted: `name: my-token:`. It removes that one only if it finds no marker below.
    let mut is_below_name = false;
    let mut next_line = 0;
    for line in text.split_inclusive('\n') {
        #[cfg(test)]
        crate::test_cost::charge(line.len());
        let line_start = next_line;
        next_line += line.len();
        let content = line.trim_ascii();
        if line_start < list_end || content.is_empty() || content.starts_with('#') || content.starts_with("//") {
            continue;
        }
        let mut entry = content;
        while let Some(item) = entry.strip_prefix('-').filter(|item| item.is_empty() || starts_with_blank(item)) {
            entry = item.trim_ascii_start();
        }
        let is_item = entry.len() < content.len();
        let indent = line.len() - line.trim_ascii_start().len();
        let column = indent + content.len() - entry.len();
        // YAML allows the items of a list at the indent of its name.
        if heading.is_some_and(|heading| indent > heading || is_item && indent == heading) {
            let member = match after_name_marker(entry) {
                Some(rest) => {
                    let names = names.get_or_insert_with(|| names_before_values(original));
                    Some((names.get(rest.trim_ascii()).copied().unwrap_or(HIDDEN_NAME), rest))
                }
                None => split_member(entry).or(is_item.then_some(("", entry))),
            };
            if let Some((name, rest)) = member
                && !is_below_name
                && !is_judged_by_rule_5(entry, name)
                && let Some((start, end)) = member_value(name, rest)
            {
                let rest_start = line_start + column + entry.len() - rest.len();
                spans.push((rest_start + start, rest_start + end, None));
            }
        } else {
            heading = is_secret_heading(entry).then_some(column);
        }
        is_below_name = ends_in_named_value(entry);
        if opens_commented_list(content) && next_line >= read_end {
            (list_end, read_end) = add_strings(text, next_line, &mut spans);
        }
    }
    replace_late(text, &spans)
}

/// `text` with a marker for each of `spans`, which rules 9 to 12 found, and how many they are.
fn replace_late(text: &str, spans: &[Replacement]) -> Option<(String, usize)> {
    if spans.is_empty() {
        return None;
    }
    let out = replace_spans(text, spans, |out, (start, end, _)| {
        out.push_str(if holds_key_line(&text[start..end]) { LONG_MARKER } else { SECRET_MARKER });
    });
    Some((out, spans.len()))
}

/// Stands for the name of a member that says nothing about its value.
const HIDDEN_NAME: &str = "member";

/// What follows the marker that `entry` starts with, if that stands for a name: `[REDACTED:secret]`
/// for `name:`, `[REDACTED:secret]:` for `"name":`, and `[REDACTED:secret] :` for `name :`.
fn after_name_marker(entry: &str) -> Option<&str> {
    let rest = entry.strip_prefix(SECRET_MARKER)?;
    let is_end = |rest: &&str| rest.is_empty() || starts_with_blank(rest);
    rest.trim_ascii_start().strip_prefix(':').filter(is_end).or(Some(rest).filter(is_end))
}

/// The name of the member before each value in `original`, in which no rule has replaced one.
/// Nothing tells which of several lines with the same value a member came from, so a name that
/// can keep the value readable only counts if all of them have one: else it is [`HIDDEN_NAME`].
fn names_before_values<'a>(original: &'a str) -> HashMap<&'a str, &'a str> {
    // Words behind a word that is no name. They are kept like those of a description.
    const PROSE: &str = "description";
    let mut names = HashMap::new();
    let mut add = |name: &'a str, value: &'a str| {
        #[cfg(test)]
        crate::test_cost::charge(value.len());
        names.entry(value.trim_ascii()).and_modify(|known| if *known != name { *known = HIDDEN_NAME }).or_insert(name);
    };
    for line in original.lines() {
        let entry = line.trim_ascii_start().trim_start_matches(['-', ' ', '\t']);
        if let Some((name, rest)) = split_member(entry) {
            let is_known = names_a_reference(name) || name.eq_ignore_ascii_case("key");
            add(if is_known { name } else { HIDDEN_NAME }, rest);
        } else if let Some((word, rest)) = entry.split_once([' ', '\t']) {
            let rest = rest.trim_ascii();
            let is_prose = without_comment(rest).contains([' ', '\t']) && !rest.starts_with(['"', '\'']);
            if word.contains(['\\', '"', '\'', '(', '`']) {
                // Rule 5 can take more than this word for one: all of `my\ name:`.
                let after = [rest.rsplit_once(": "), rest.rsplit_once([' ', '\t'])];
                after.into_iter().flatten().for_each(|(_, value)| add(HIDDEN_NAME, value));
            }
            add(if is_prose { PROSE } else { HIDDEN_NAME }, rest);
        }
    }
    names
}

fn starts_with_blank(text: &str) -> bool {
    text.starts_with([' ', '\t'])
}

/// The name of a YAML member, without quotes, and what follows its `:`.
fn split_member(entry: &str) -> Option<(&str, &str)> {
    let (name, rest) = match entry.strip_prefix(['"', '\'']) {
        Some(quoted) => quoted.split_once(&entry[..1])?,
        None => {
            let (word, rest) = entry.split_at(entry.find([' ', '\t']).unwrap_or(entry.len()));
            match word.strip_suffix(':') {
                Some(name) => return Some((name, rest)),
                None => (word, rest),
            }
        }
    };
    let rest = rest.trim_ascii_start().strip_prefix(':')?;
    (rest.is_empty() || starts_with_blank(rest)).then_some((name, rest))
}

/// Whether rule 5 has judged the value of the member `name` that `entry` starts with: the last
/// word of the name holds a secret word, and no quote stands behind it. A marker that rule 5 did
/// not put there would make it take the name on the next line for a part of the value when a chat
/// is compacted.
fn is_judged_by_rule_5(entry: &str, name: &str) -> bool {
    let word = name.rsplit(|c: char| !c.is_ascii() || !is_ident_char(c as u8)).next().unwrap_or(name);
    !entry.starts_with(['"', '\'', '[']) && has_secret_keyword(word.as_bytes())
}

/// Whether a secret name and `:` or `=` end the value of `entry`, or an `entry` that is no member.
/// A name with a space alone (`API key:`) is no value.
fn ends_in_named_value(entry: &str) -> bool {
    const MARKS: [char; 6] = ['"', '\'', '`', '\\', ':', '='];
    if is_one_of(entry.as_bytes(), &["api key:", "access key:", "secret key:"]) {
        return false;
    }
    let value = split_member(entry).map_or(entry, |(_, rest)| rest);
    let name = value.trim_end_matches(MARKS);
    let word = name.rsplit(|c: char| !c.is_ascii() || !is_ident_char(c as u8)).next().unwrap_or(name);
    value[name.len()..].contains([':', '=']) && (has_secret_keyword(word.as_bytes()) || word.eq_ignore_ascii_case("key"))
}

/// Whether `entry` is only a name that ends in a secret word, and `:`. Not `tokenizer:` or
/// `max_tokens:`. Below another name rule 5 has replaced it.
fn is_secret_heading(entry: &str) -> bool {
    let opens = |rest: &str| {
        let rest = rest.trim_ascii_start();
        rest.is_empty() || rest.starts_with('#')
    };
    after_name_marker(entry).is_some_and(opens)
        || split_member(entry).is_some_and(|(name, rest)| opens(rest) && ends_in_secret_word(name))
}

fn ends_in_secret_word(name: &str) -> bool {
    const MORE_KEYS: [&[u8]; 6] = [b"secretkey", b"secret_key", b"secret-key", b"secret.key", b"access.key", b"api.key"];
    let name = name.as_bytes();
    let singular = name.strip_suffix(b"s").or(name.strip_suffix(b"S")).unwrap_or(name);
    let ends_in = |word: &&[u8]| {
        singular.len().checked_sub(word.len()).is_some_and(|start| singular[start..].eq_ignore_ascii_case(word))
    };
    name.iter().all(|&b| is_ident_char(b))
        && !names_an_amount(name)
        && SECRET_KEYWORDS.iter().chain(&MORE_KEYS).any(ends_in)
}

/// Start and end of the value to hide in `rest`, what follows the `:` of the member `name`
/// below a secret name. An item that is no member has an empty name.
fn member_value(name: &str, rest: &str) -> Option<(usize, usize)> {
    const MIN_CHARS: usize = 4;
    let mut value = rest.trim_ascii_start();
    if value.starts_with('&') {
        value = value.split_once([' ', '\t'])?.1.trim_ascii_start();
    }
    let quoted = value.strip_prefix(['"', '\'']);
    let start = rest.len() - quoted.unwrap_or(value).len();
    let value = match quoted {
        Some(quoted) => quoted.split_once(&value[..1])?.0,
        None => without_comment(value),
    };
    let generated_end = generated_value_end(value, 0)
        .filter(|&end| value[end..].bytes().all(|b| matches!(b, b'\\' | b',' | b';' | b')' | b']' | b'}')));
    let value = if name.is_empty() { &value[..generated_end?] } else { value };
    let is_kept = !is_inert(value)
        || value.chars().count() < MIN_CHARS
        || names_a_reference(name)
        || name.eq_ignore_ascii_case("key") && generated_end.is_none()
        || quoted.is_none() && (is_plain_constant(value) || opens_lines(value))
        || is_reference(value, generated_end.is_some());
    (!is_kept).then_some((start, start + value.len()))
}

/// Whether `value` only opens a map or a list, with a comment behind the bracket.
fn opens_lines(value: &str) -> bool {
    value.strip_prefix(['[', '{']).is_some_and(|rest| {
        let rest = rest.trim_ascii_start();
        rest.starts_with('#') || rest.starts_with("//")
    })
}

/// Whether no rule can start in `value` or pair a quote in it with one outside. When a chat
/// is compacted, the other rules read the text again, and what they remove there can hang on
/// such a quote or name: without it, text that they removed before would be sent.
fn is_inert(value: &str) -> bool {
    !value.contains(['"', '\'', '\\', '`']) && !value.contains("[REDACTED:") && !names_a_value(value.as_bytes())
}

/// `value`, the rest of a line, up to a YAML comment.
fn without_comment(value: &str) -> &str {
    let is_comment = |&(at, _): &(usize, &str)| at == 0 || value.as_bytes()[at - 1].is_ascii_whitespace();
    let end = value.match_indices('#').find(is_comment).map_or(value.len(), |(at, _)| at);
    value[..end].trim_ascii_end()
}

/// Whether the member `name` holds the name, the place or the kind of a secret, not the secret:
/// - `name`: Kubernetes (`imagePullSecrets`), and lists of named values
/// - `file`, `environment`, `source`, `target`: docker compose
/// - `path`: Kubernetes volumes
/// - `repository`, `tag`: the image in the values of Helm
/// - `type`, `format`, `title`, `description`, `in`, `$ref`: OpenAPI and the inputs of GitHub Actions
///
/// `key` is no such name: it can hold the name of a secret (`secretKeyRef`) or the secret.
fn names_a_reference(name: &str) -> bool {
    const NAMES: [&str; 14] = [
        "name", "file", "environment", "source", "target", "path", "repository", "tag", "type", "format", "title", "description",
        "in", "$ref",
    ];
    is_one_of(name.as_bytes(), &NAMES)
}

/// Whether `value`, which has no quotes, is a number, a quantity (`128Mi`, `100m`), a boolean,
/// `null`, an alias or a type.
fn is_plain_constant(value: &str) -> bool {
    const UNITS: [&str; 9] = ["Ki", "Mi", "Gi", "Ti", "ms", "m", "s", "h", "d"];
    is_number(value)
        || UNITS.iter().any(|unit| value.strip_suffix(unit).is_some_and(is_number))
        || is_one_of(value.as_bytes(), &["true", "false", "null"])
        || value.starts_with('*') && !value.contains(' ')
        || is_type_name(value)
}

/// Whether `value` is an address, a path, a reference of OpenAPI or CloudFormation, or a
/// template or variable that is filled in later. The default in `${NAME:-default}` can be the
/// secret, and base64 can start with a `/`.
fn is_reference(value: &str, looks_generated: bool) -> bool {
    let after_dollar = value.strip_prefix('$');
    let is_template = after_dollar.unwrap_or(value).starts_with("{{") && value.ends_with("}}");
    let is_variable = after_dollar.is_some_and(|name| match name.strip_prefix('{') {
        Some(name) => name.strip_suffix('}').is_some_and(|name| name.bytes().all(is_ident_char)),
        None => name.bytes().all(|b| is_word_byte(b) && !b.is_ascii_lowercase()),
    });
    let is_base64 = |rest: &str| looks_generated && !rest.contains(['/', '.']);
    let is_path = value.strip_prefix('/').is_some_and(|rest| !is_base64(rest))
        || ["./", "../", "~/", "#/"].iter().any(|start| value.starts_with(start));
    let is_named = ["!Ref ", "!Sub "].iter().any(|start| value.starts_with(start));
    is_template || is_variable || is_named || is_address(value) || is_path && !starts_with_aws_secret(value.as_bytes())
}

/// Whether `line` ends in a secret name, `:` or `=`, `[` and a comment.
fn opens_commented_list(line: &str) -> bool {
    let is_comment = |rest: &str| rest.starts_with('#') || rest.starts_with("//");
    let bracket = line.match_indices('[').find(|(at, _)| is_comment(line[at + 1..].trim_ascii_start()));
    bracket.is_some_and(|(at, _)| {
        let before = line[..at].trim_ascii_end();
        let name = before.trim_end_matches([':', '=']);
        let quoted = name.trim_ascii_end().trim_end_matches(['"', '\'']);
        let is_name_char = |c: char| c.is_ascii() && is_ident_char(c as u8);
        name.len() < before.len() && ends_in_secret_word(&quoted[quoted.trim_end_matches(is_name_char).len()..])
    })
}

/// Adds the strings of a list from `at` on, with commas and comments between them, and returns
/// the end of the last one and where the list stops.
fn add_strings(text: &str, mut at: usize, spans: &mut Vec<Replacement>) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut end = at;
    loop {
        #[cfg(test)]
        let step_start = at;
        at = skip_whitespace(bytes, at);
        match bytes[at..] {
            [b',', ..] => at += 1,
            [b'#', ..] | [b'/', b'/', ..] => at += text[at..].find('\n').unwrap_or(text.len() - at),
            [b'"' | b'\'', ..] => {
                let value_end = quoted_value_end(text, at, false);
                if let Some(value_end) = value_end
                    && is_inert(&text[at + 1..value_end - 1])
                {
                    spans.push((at + 1, value_end - 1, None));
                }
                // A short string is no value.
                let Some(string_end) = value_end.or_else(|| closing_quote(bytes, at + 1, at + 1)) else { break };
                at = string_end;
                end = string_end;
            }
            _ => break,
        }
        #[cfg(test)]
        crate::test_cost::charge(at - step_start);
    }
    (end, at)
}

/// Rule 10: what stands on the lines below a secret name in forms that rule 5 does not know:
/// - a YAML block whose name stands behind a quote: `-p 'token: |`
/// - the items of a list on lines of their own, also of a bash array: strings, and words that
///   look generated
/// - the first word or string behind a shell line continuation: `--token=\`
///
/// Like rule 9 it runs late and only adds to what the others remove (`can_go`).
fn redact_lines_below(text: &str) -> Option<(String, usize)> {
    let mut spans: Vec<Replacement> = Vec::new();
    add_lines_below(text, 0, "\n", &mut spans);
    replace_late(text, &spans)
}

/// Rule 10 for lines that end in a literal `\n` in a string, as for `printf`. There a block can
/// also start at the start of its line.
fn redact_literal_lines_below(text: &str) -> Option<(String, usize)> {
    let mut spans: Vec<Replacement> = Vec::new();
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let line_end = line_start + line.len();
        if line.contains(r"\n") {
            add_lines_below(&text[..line_end], line_start, r"\n", &mut spans);
        }
        line_start = line_end;
    }
    replace_late(text, &spans)
}

/// Adds what rule 10 finds in `text` from `next_line` on, in lines that end in `line_break`, in
/// the order of the text.
fn add_lines_below(text: &str, mut next_line: usize, line_break: &str, spans: &mut Vec<Replacement>) {
    // Column of what opens a block, and the quote right before its name, which also ends the
    // block. In `- token: |` the name is a member of an item, and its siblings stand below it.
    let mut block: Option<(usize, Option<char>)> = None;
    // Where the last scan for the items of a list stopped. No text is scanned twice, which
    // keeps this linear and what it adds in order.
    let mut scanned = 0;
    for line in text[next_line..].split_inclusive(line_break) {
        #[cfg(test)]
        crate::test_cost::charge(line.len());
        let line_start = next_line;
        next_line += line.len();
        let line = line.strip_suffix(line_break).unwrap_or(line);
        let mut content = line.trim_ascii();
        if content.is_empty() || next_line < scanned {
            continue;
        }
        let start = line.len() - line.trim_ascii_start().len();
        let mut indent = line.len() - line.trim_start_matches(' ').len();
        // YAML has no tabs here. Lines in them are left: the marker of one with a blank would make
        // rule 5 read on to the next name when a chat is compacted.
        block = block.filter(|&(opener, _)| indent > opener && !line[..start].contains('\t'));
        if let Some((opener, quote)) = block {
            let block_end = quote.and_then(|quote| content.find(quote));
            // Without that quote only what closes the text around the block is no part of it.
            let is_closing = |c: char| matches!(c, '"' | '\'' | '\\' | '}' | ']' | ')');
            let value = match block_end {
                Some(end) => content[..end].trim_end_matches('\\'),
                None => {
                    let end = content.find(['"', '\'', '\\']).filter(|&at| content[at..].chars().all(is_closing));
                    &content[..end.unwrap_or(content.len())]
                }
            };
            add_value(text, line_start + start, value.len(), spans);
            let Some(end) = block_end else { continue };
            // The next block can start behind it.
            block = None;
            content = &content[end..];
            indent = opener;
        }
        if let Some(before) = opens_block(content) {
            let after_dashes = content.trim_start_matches(['-', ' ', '\t']);
            let is_item = content.starts_with("- ");
            let column = if is_item { indent + content.len() - after_dashes.len() } else { indent };
            // Not the quote of a quoted name.
            let quote = before.chars().next_back().filter(|&c| matches!(c, '"' | '\'') && !content[before.len()..].contains(c));
            block = Some((column, quote));
        } else if opens_list(content) {
            scanned = add_items(text, next_line, line_break, spans);
        } else if content.strip_suffix('\\').and_then(|before| before_secret_name(before, &['='])).is_some() {
            add_first_word(text, next_line, spans);
        }
    }
}

/// Adds the value at `start` if it can go.
fn add_value(text: &str, start: usize, len: usize, spans: &mut Vec<Replacement>) {
    if can_go(&text[start..start + len]) {
        spans.push((start, start + len, None));
    }
}

/// Whether rules 10 and 11 can take `value` out of the text without showing more of the rest
/// when a chat is compacted: no other rule starts in it, also not rule 11 (`password!: `).
fn can_go(value: &str) -> bool {
    value.chars().nth(3).is_some() && is_inert(value) && !value.contains("!:") && !value.contains("?:")
}

/// Whether the quote at `at` opens a string. The one before it can have opened a value that this
/// one closes: `x='\npassword!: string = 'abcd'`. When a chat is compacted, rule 5 reads such a
/// value, and would show more of it with a marker behind the quote.
fn opens_string(bytes: &[u8], at: usize) -> bool {
    let before = bytes[..at].iter().rposition(|&b| b == bytes[at]);
    #[cfg(test)]
    crate::test_cost::charge(at - before.unwrap_or(0));
    !before.is_some_and(|quote| matches!(bytes[..quote].trim_ascii_end().last(), Some(b'=' | b':')))
}

/// Whether `line` ends in a secret name and the start of a list: `tokens: [`, or `TOKENS=(` in a
/// shell. With a blank before the `(` it is a tuple or a call in code.
fn opens_list(line: &str) -> bool {
    let before = line.strip_suffix('[').or_else(|| line.strip_suffix('(').filter(|before| before.ends_with('=')));
    before.and_then(|before| before_secret_name(before, &[':', '='])).is_some()
}

/// Whether `line` ends in a secret name and the start of a YAML block: `token: |-`. The name
/// is the first word or stands behind a quote, unlike in `Unexpected token: >`. Returns what
/// stands before it.
fn opens_block(line: &str) -> Option<&str> {
    let is_option = |c: char| matches!(c, '+' | '-') || c.is_ascii_digit();
    let before = line.trim_end_matches(is_option).strip_suffix(['|', '>']);
    before.and_then(|before| before_secret_name(before, &[':'])).filter(|before| {
        before.ends_with(['"', '\'']) || before.bytes().all(|b| matches!(b, b'-' | b' ' | b'\t'))
    })
}

/// What stands before the secret name, quoted or not, that `text` ends in with one of
/// `separators` behind it.
fn before_secret_name<'a>(text: &'a str, separators: &[char]) -> Option<&'a str> {
    let text = text.trim_ascii_end();
    let name = text.trim_end_matches(separators);
    let name_end = name.trim_ascii_end().trim_end_matches(['"', '\'']);
    let before = name_end.trim_end_matches(|c: char| c.is_ascii() && is_ident_char(c as u8));
    (name.len() < text.len() && ends_in_secret_word(&name_end[before.len()..])).then_some(before)
}

/// Adds the items of the list from `at` on, with commas and comments between them, and returns
/// where it stops. All of them stay without a closing bracket there, which is no list but a line
/// of a log, and with an item in which another rule can start: when a chat is compacted, such a
/// rule can hang on the next item (`is_inert`).
fn add_items(text: &str, mut at: usize, line_break: &str, spans: &mut Vec<Replacement>) -> usize {
    let bytes = text.as_bytes();
    let count = spans.len();
    let mut can_all_go = true;
    loop {
        #[cfg(test)]
        let step_start = at;
        at = skip_whitespace(bytes, at);
        let rest = &text[at..];
        // Text joined to a marker or a string is a part of a longer value.
        let is_joined = matches!(bytes[at - 1], b']' | b'"' | b'\'');
        let step = match bytes[at..] {
            [b',', ..] => 1,
            [b'#', ..] | [b'/', b'/', ..] => rest.find(line_break).unwrap_or(rest.len()),
            [quote @ (b'"' | b'\''), ..] if !is_joined => {
                let Some(len) = rest[1..].find([char::from(quote), '\n', '\\']).filter(|len| bytes[at + 1 + len] == quote) else {
                    break;
                };
                can_all_go &= is_inert(&rest[1..=len]) && opens_string(bytes, at);
                add_value(text, at + 1, len, spans);
                len + 2
            }
            _ => {
                if let Some(len) = line_break_len(bytes, at).or_else(|| marker_len(rest)) {
                    len
                } else {
                    let is_end = |c: char| c.is_ascii_whitespace() || ",\"'`\\()[]{}".contains(c);
                    let len = rest.find(is_end).unwrap_or(rest.len());
                    // A name with a value is no item: the list was never closed, or holds maps.
                    if len == 0 || is_joined || rest[..len].ends_with(':') {
                        break;
                    }
                    can_all_go &= is_inert(&rest[..len]);
                    // `decode64(` is a call.
                    let is_call = rest[len..].starts_with('(');
                    if let Some(end) = generated_value_end(&text[..at + len], at).filter(|_| !is_call) {
                        add_value(text, at, end - at, spans);
                    }
                    len
                }
            }
        };
        at += step;
        #[cfg(test)]
        crate::test_cost::charge(at - step_start);
    }
    if !can_all_go || !matches!(bytes.get(at), Some(b']' | b')')) {
        spans.truncate(count);
    }
    at
}

/// Adds the first word or string of the line at `at`, unless a name there has a value of its own.
fn add_first_word(text: &str, at: usize, spans: &mut Vec<Replacement>) {
    let line = text[at..].split(['\n', '\\']).next().unwrap_or_default();
    #[cfg(test)]
    crate::test_cost::charge(line.len());
    if names_a_value(line.as_bytes()) {
        return;
    }
    let value = line.trim_ascii_start();
    let start = at + line.len() - value.len();
    if let Some(quoted) = value.strip_prefix(['"', '\'']).filter(|_| opens_string(text.as_bytes(), start)) {
        add_value(text, start + 1, quoted.find(&value[..1]).unwrap_or(0), spans);
    } else {
        add_value(text, start, value.find(|c: char| c.is_ascii_whitespace()).unwrap_or(value.len()), spans);
    }
}

/// `text` with the rest of the line hidden behind the first word of a passphrase, which has
/// blanks more often than a password. Only a word that a rule has hidden is extended, so code
/// and templates stay, and only one without quotes, which `original` tells: the text before any
/// rule.
fn extend_passphrases<'a>(text: Cow<'a, str>, original: &str) -> Cow<'a, str> {
    let mut starts = HashSet::new();
    let mut has_member = false;
    for line in original.lines() {
        #[cfg(test)]
        crate::test_cost::charge(line.len());
        if let Some((start, is_member)) = passphrase_start(line)
            && opening_quote_len(&line.as_bytes()[start..]) == 0
        {
            starts.insert(&line[..start]);
            has_member |= is_member;
        }
    }
    if starts.is_empty() {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        #[cfg(test)]
        crate::test_cost::charge(line.len());
        let value = passphrase_start(line)
            .filter(|&(start, _)| starts.contains(&line[..start]))
            .or_else(|| start_behind_hidden_name(line).filter(|_| has_member).map(|start| (start, true)))
            .map(|(start, is_member)| (start, if is_member { without_comment(&line[start..]) } else { line[start..].trim_ascii_end() }));
        match value {
            Some((start, value)) if !value.starts_with(CODE_MARKER) && marker_len(value).is_some_and(|len| len < value.len()) => {
                out.push_str(&line[..start]);
                out.push_str(if holds_key_line(value) { LONG_MARKER } else { value_marker(value) });
                out.push_str(&line[start + value.len()..]);
            }
            _ => out.push_str(line),
        }
    }
    Cow::Owned(out)
}

/// Where the value starts in a `line` such as `GPG_PASSPHRASE=...`, as `env` and `export -p` print
/// it, or `passphrase: ...`, as in YAML, and whether it is the second form.
fn passphrase_start(line: &str) -> Option<(usize, bool)> {
    let entry = line.trim_ascii_start();
    let variable = ["export ", "declare -x "].iter().find_map(|word| entry.strip_prefix(word)).unwrap_or(entry);
    let member = entry.trim_start_matches("- ").trim_start_matches(' ');
    let value = |entry: &str, separator: u8| {
        let name_end = run_end(entry.as_bytes(), 0, is_ident_char);
        let is_named = entry.as_bytes().get(name_end) == Some(&separator) && holds_passphrase(&entry.as_bytes()[..name_end]);
        is_named.then_some((line.len() - entry.len() + name_end + 1, name_end))
    };
    if let Some((start, name_end)) = value(variable, b'=')
        && variable.as_bytes()[..name_end].iter().all(|&b| is_word_byte(b) && !b.is_ascii_lowercase())
    {
        return Some((start, false));
    }
    let (start, _) = value(member, b':')?;
    Some((run_end(line.as_bytes(), start, |b| matches!(b, b' ' | b'\t')), true))
}

/// The same below a secret name, where rule 5 has hidden the name of the first member as well:
/// `[REDACTED:secret] [REDACTED:secret] ...`.
fn start_behind_hidden_name(line: &str) -> Option<usize> {
    let entry = line.trim_ascii_start().trim_start_matches("- ").trim_start_matches(' ');
    let value = after_name_marker(entry)?.trim_ascii_start();
    marker_len(value).map(|_| line.len() - value.len())
}

fn holds_passphrase(name: &[u8]) -> bool {
    const WORD: &[u8] = b"passphrase";
    name.windows(WORD.len()).any(|part| part.eq_ignore_ascii_case(WORD))
}

/// Rule 11: strings that the others leave behind a secret name and a type:
/// `password!: string = "..."`, `API key: str = "..."`, `password: str = (b"...")`. It only
/// adds, like rule 10.
fn redact_typed_strings(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut spans: Vec<Replacement> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let word_end = at + bytes[at..].iter().take_while(|&&b| is_ident_char(b)).count();
        if word_end > at
            && at_word_start(bytes, at)
            && let Some((start, end)) = typed_string(text, at, word_end)
        {
            spans.push((start, end, None));
            at = end;
        } else {
            at = word_end.max(at + 1);
        }
    }
    replace_late(text, &spans)
}

fn typed_string(text: &str, key_start: usize, key_end: usize) -> Option<(usize, usize)> {
    const MAX_MARKS: usize = 2;
    let bytes = text.as_bytes();
    if !has_secret_keyword(&bytes[key_start..key_end]) && !is_spaced_key(bytes, key_start, key_end) {
        return None;
    }
    let type_start = key_end + usize::from(matches!(bytes.get(key_end), Some(b'!' | b'?')));
    let start = annotated_value_start(text, type_start)?;
    let marks = bytes[start..].iter().take(MAX_MARKS).take_while(|b| matches!(b, b'(' | b'*')).count();
    let start = skip_string_prefix(bytes, start + marks);
    let end = quoted_value_end(text, start, false)?;
    let value = &text[start + 1..end - 1];
    // With a string joined to it this is a part of a longer value, which a compaction can hide.
    let is_whole = !text[end..].starts_with(['"', '\'']);
    (is_whole && can_go(value) && !is_address(value) && opens_string(bytes, start)).then_some((start + 1, end - 1))
}

/// Looks for a secret of one form that starts at a position of the text: start and end of what
/// to hide, or the next position to look at. That one lies behind what was read to its end, so
/// that no text is read again for each start in it, which keeps the scan linear.
type FormFinder = fn(&str, usize) -> Result<(usize, usize), usize>;

/// Rule 12: forms that stand for themselves, whatever the other rules think of them. Like
/// rules 9 to 11 they come last and only add, so the others still see the text around them.
const FORMS: [FormFinder; 9] = [
    url_password,
    basic_credentials,
    cookie_value,
    vendor_token,
    weak_name_value,
    value_beside_name,
    netrc_password,
    pgpass_password,
    mysql_password,
];

/// The forms of rule 12 that run over the finished text of all the other rules: a marker they
/// leave can then change nothing that those find, so they only add.
const LAST_FORMS: [FormFinder; 1] = [shaped_token];

/// Reads the command that starts at a position of the text, if one does, and adds its
/// passwords. Returns the next position to look at, behind all that was read.
type CommandReader = fn(&str, usize, &mut Vec<Replacement>) -> usize;

/// The commands of rule 12, which can have more than one password each. They run last, too.
const COMMANDS: [CommandReader; 3] = [curl_passwords, sshpass_passwords, wget_passwords];

/// The names of rule 12 that end in `pwd`. They run behind the commands: their value can be empty
/// or a whole word, and the program in or behind it (`MYSQL_PWD= mysql -p...`) must be read first.
const PWD_FORMS: [FormFinder; 1] = [pwd_name_value];

/// Shortest secret of these forms, as in rule 5.
const MIN_SECRET_CHARS: usize = 4;

fn redact_known_forms(text: &str) -> Option<(String, usize)> {
    redact_forms(text, &FORMS)
}

fn redact_last_forms(text: &str) -> Option<(String, usize)> {
    let out = redact_forms(text, &LAST_FORMS);
    let current = out.as_ref().map_or(text, |(text, _)| text);
    let out = add_hits(redact_commands(current, &COMMANDS), out);
    let current = out.as_ref().map_or(text, |(text, _)| text);
    add_hits(redact_forms(current, &PWD_FORMS), out)
}

/// `next` with the replacements of the stage before it.
fn add_hits(next: Option<(String, usize)>, before: Option<(String, usize)>) -> Option<(String, usize)> {
    match (next, before) {
        (Some((text, hits)), Some((_, earlier))) => Some((text, hits + earlier)),
        (next, before) => next.or(before),
    }
}

fn redact_commands(text: &str, commands: &[CommandReader]) -> Option<(String, usize)> {
    let mut out: Option<(String, usize)> = None;
    for read in commands {
        let current = out.as_ref().map_or(text, |(text, _)| text);
        let mut spans: Vec<Replacement> = Vec::new();
        let mut at = 0;
        while at < current.len() {
            at = read(current, at, &mut spans);
        }
        if let Some((replaced, hits)) = replace_late(current, &spans) {
            out = Some((replaced, hits + out.map_or(0, |(_, hits)| hits)));
        }
    }
    out
}

fn redact_forms(text: &str, forms: &[FormFinder]) -> Option<(String, usize)> {
    let mut out: Option<(String, usize)> = None;
    for find in forms {
        let current = out.as_ref().map_or(text, |(text, _)| text);
        let mut spans: Vec<Replacement> = Vec::new();
        let mut at = 0;
        while at < current.len() {
            at = match find(current, at) {
                Ok((start, end)) => {
                    add_secret(current, &mut spans, start, end);
                    end
                }
                Err(next) => next,
            };
        }
        if let Some((replaced, hits)) = replace_late(current, &spans) {
            out = Some((replaced, hits + out.map_or(0, |(_, hits)| hits)));
        }
    }
    out
}

fn add_secret(text: &str, spans: &mut Vec<Replacement>, start: usize, end: usize) {
    add_secret_if(text, spans, (start, end), |_| true);
}

/// Adds `start..end` unless it is too short, replaced already or no secret for `is_secret`.
fn add_secret_if(text: &str, spans: &mut Vec<Replacement>, (start, end): (usize, usize), is_secret: impl Fn(&str) -> bool) {
    let (start, end) = whole_chars(text, start, end);
    let value = &text[start..end];
    if is_secret(value) && !is_replaced(value) && value.chars().nth(MIN_SECRET_CHARS - 1).is_some() {
        spans.push((start, end, None));
    }
}

/// End of the run of bytes from `start` on for which `is_part` holds.
fn run_end(bytes: &[u8], start: usize, is_part: impl Fn(u8) -> bool) -> usize {
    let len = bytes[start..].iter().take_while(|&&b| is_part(b)).count();
    #[cfg(test)]
    crate::test_cost::charge(len);
    start + len
}

/// `scheme://user:<password>@host`
fn url_password(text: &str, at: usize) -> Result<(usize, usize), usize> {
    let bytes = text.as_bytes();
    if !bytes[at..].starts_with(b"://") || at == 0 || !bytes[at - 1].is_ascii_alphanumeric() {
        return Err(at + 1);
    }
    let start = at + b"://".len();
    // An address in brackets is a host.
    if bytes.get(start) == Some(&b'[') {
        return Err(start);
    }
    let is_part = |b: u8| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>');
    // The next address starts behind the `/` that ends this, so no text is read for two of them.
    let authority_end = run_end(bytes, start, |b| is_part(b) && !matches!(b, b'/' | b'?' | b'#'));
    // Not the colon in the marker of a part of the user name.
    let is_separator = |&at: &usize| bytes[at] == b':' && !bytes[start..at].ends_with(b"[REDACTED");
    let Some(colon) = (start..authority_end).find(is_separator) else { return Err(start) };
    let last_at = |end: usize| bytes[colon + 1..end].iter().rposition(|&b| b == b'@').map(|len| colon + 1 + len);
    let end = match last_at(authority_end) {
        Some(end) => end,
        // The `@` can end the user name, or the text before it is a host with its port.
        None if bytes[colon + 1..authority_end].iter().all(u8::is_ascii_digit) || bytes[start..colon].contains(&b'@') => {
            return Err(start);
        }
        // A password can hold characters that should be encoded. Without an `@` in the whole word
        // no address in it has a password either.
        None => {
            let word_end = run_end(bytes, authority_end, is_part);
            let Some(end) = last_at(word_end) else { return Err(word_end) };
            end
        }
    };
    if is_placeholder(&text[colon + 1..end]) { Err(end) } else { Ok((colon + 1, end)) }
}

/// Whether `value` stands for one that is filled in or was left out.
fn is_placeholder(value: &str) -> bool {
    let is_in = |start: &str, end: char| value.starts_with(start) && value.ends_with(end);
    let looks_generated = generated_value_end(value, 0) == Some(value.len());
    is_reference(value, looks_generated)
        || value.starts_with("$(")
        || is_in("{", '}')
        || is_in("<", '>')
        || value.bytes().all(|b| matches!(b, b'*' | b'x' | b'X' | b'.'))
}

/// Whether `text` starts with words in angle brackets: `<your password>`.
fn opens_placeholder(text: &str) -> bool {
    const MAX_LEN: usize = 64;
    let words = text.strip_prefix('<').and_then(|rest| rest.bytes().take(MAX_LEN).find(|&b| !is_ident_char(b) && b != b' '));
    words == Some(b'>')
}

/// `Basic <base64 of user:password>`. Behind `Authorization:` it can also be cut.
fn basic_credentials(text: &str, at: usize) -> Result<(usize, usize), usize> {
    const SCHEME: &[u8] = b"basic";
    const HEADER: &[u8] = b"authorization";
    const MIN_CUT_LEN: usize = 8;
    let bytes = text.as_bytes();
    let scheme_end = at + SCHEME.len();
    if !at_word_start(bytes, at) || !bytes.get(at..scheme_end).is_some_and(|word| word.eq_ignore_ascii_case(SCHEME)) {
        return Err(at + 1);
    }
    let start = run_end(bytes, scheme_end, |b| matches!(b, b' ' | b'\t'));
    let end = run_end(bytes, start, |b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'));
    if start == scheme_end || start == end {
        return Err(start);
    }
    let before = text[..at].trim_end_matches([' ', '\t', ':', '=', '"', '\'', '\\']).as_bytes();
    let is_header = before.len().checked_sub(HEADER.len()).is_some_and(|start| before[start..].eq_ignore_ascii_case(HEADER));
    let value = &bytes[start..end];
    let is_cut = is_header && value.len() >= MIN_CUT_LEN && value.iter().any(u8::is_ascii_digit);
    if is_cut || decodes_to_pair(value) { Ok((start, end)) } else { Err(end) }
}

/// Whether `value` is base64 of text with a `:` in it, which prose never is.
fn decodes_to_pair(value: &[u8]) -> bool {
    let mut decoded = Vec::with_capacity(value.len());
    let mut bits = 0u32;
    let mut count = 0;
    for &b in value.iter().take_while(|&&b| b != b'=') {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            _ => 63,
        };
        bits = bits << 6 | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    decoded.contains(&b':') && String::from_utf8(decoded).is_ok_and(|pair| !pair.contains(char::is_control))
}

/// `Cookie: name=<value and all other cookies>` and `Set-Cookie: name=<value>; ...`
fn cookie_value(text: &str, at: usize) -> Result<(usize, usize), usize> {
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let name_end = run_end(bytes, at, is_ident_char);
    let is_set = bytes[at..name_end].eq_ignore_ascii_case(b"set-cookie");
    if !is_set && !bytes[at..name_end].eq_ignore_ascii_case(b"cookie") {
        return Err(name_end);
    }
    let name_quote = opening_quote_len(&bytes[name_end..]);
    let colon = name_end + name_quote;
    if bytes.get(colon) != Some(&b':') {
        return Err(name_end);
    }
    let mut start = run_end(bytes, colon + 1, |b| matches!(b, b' ' | b'\t'));
    // What ends the header: the quote around it, or around its value behind a quoted name.
    let quote = if name_quote > 0 {
        start += opening_quote_len(&bytes[start..]);
        bytes.get(start - 1).copied()
    } else {
        bytes[..at].last().copied()
    };
    let quote = quote.filter(|b| matches!(b, b'"' | b'\''));
    let equals = run_end(bytes, start, |b| b.is_ascii_graphic() && !matches!(b, b'=' | b';' | b',' | b':' | b'"' | b'\'' | b'(' | b'{' | b'['));
    if equals == start || bytes.get(equals) != Some(&b'=') {
        return Err(equals.max(name_end));
    }
    let start = equals + 1;
    let is_end = |&at: &usize| Some(bytes[at]) == quote || is_set && bytes[at] == b';' || is_line_break(bytes, at);
    let end = (start..bytes.len()).find(is_end).unwrap_or(bytes.len());
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let value = text[start..end].trim_ascii_end().trim_end_matches('\\');
    // Rule 5 takes the `;` with it.
    let is_done = is_set && value.starts_with(SECRET_MARKER);
    if is_done || is_placeholder(value) { Err(end.max(at + 1)) } else { Ok((start, start + value.len())) }
}

/// Prefix of a token, the characters it can have besides letters and digits, and how many
/// characters follow the prefix at least.
type TokenForm = (&'static str, &'static [u8], usize);

const TOKEN_FORMS: [TokenForm; 22] = [
    // OpenAI, Anthropic and others
    ("sk-", b"-_", 20),
    // Stripe
    ("sk_live_", b"", 16),
    ("sk_test_", b"", 16),
    ("rk_live_", b"", 16),
    ("rk_test_", b"", 16),
    // Slack
    ("xoxa-", b"-", 16),
    ("xoxb-", b"-", 16),
    ("xoxe-", b"-", 16),
    ("xoxp-", b"-", 16),
    ("xoxr-", b"-", 16),
    ("xoxs-", b"-", 16),
    ("xapp-", b"-", 16),
    // GitLab
    ("glpat-", b"-_.", 20),
    ("gldt-", b"-_.", 20),
    ("glrt-", b"-_.", 20),
    ("npm_", b"", 30),
    ("pypi-", b"-_", 20),
    // Google
    ("AIza", b"-_", 30),
    // Vault
    ("hvs.", b"-_", 20),
    ("hvb.", b"-_", 20),
    ("hvr.", b"-_", 20),
    (JWT_PREFIX, b"-_.", 20),
];

/// `{"` in base64, as at the start of the header of a JWT. Its parts are joined by dots.
const JWT_PREFIX: &str = "eyJ";

/// A token that shows what it is by its prefix. Words of code can have the same prefix
/// (`sk-container-id-1`), so the rest must also look random.
fn vendor_token(text: &str, at: usize) -> Result<(usize, usize), usize> {
    const MIN_PART: usize = 16;
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) {
        return Err(at + 1);
    }
    let Some((prefix, others, min_len)) = TOKEN_FORMS.iter().find(|(prefix, ..)| bytes[at..].starts_with(prefix.as_bytes())) else {
        return Err(at + 1);
    };
    let start = at + prefix.len();
    let run_end = run_end(bytes, start, |b| b.is_ascii_alphanumeric() || others.contains(&b));
    let body = text[start..run_end].trim_end_matches('.');
    let is_token = body.len() >= *min_len
        && looks_random(body.as_bytes(), MIN_PART)
        && at_word_end(bytes, run_end)
        && (*prefix != JWT_PREFIX || body.contains('.'));
    if is_token { Ok((at, start + body.len())) } else { Err(run_end) }
}

/// Whether `value` has upper case, lower case and digits, or one part of at least `min_part`
/// characters that is no word and no number.
fn looks_random(value: &[u8], min_part: usize) -> bool {
    has_mixed_characters(value)
        || value.split(|b| !b.is_ascii_alphanumeric()).any(|part| {
            part.len() >= min_part
                && part.iter().any(u8::is_ascii_digit)
                && part.iter().any(u8::is_ascii_alphabetic)
        })
}

/// The value of a name that rule 5 does not know, since it is often ordinary code:
/// `DB_PASS=...`, `STRIPE_KEY=...`.
fn weak_name_value(text: &str, at: usize) -> Result<(usize, usize), usize> {
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let name_end = run_end(bytes, at, is_ident_char);
    let name = &bytes[at..name_end];
    let is_password = names_a_password(name);
    if !is_password && !names_a_key(name) {
        return Err(name_end);
    }
    let Some(start) = weak_value_start(text, at, name_end) else { return Err(name_end) };
    if let Some((start, end)) = quoted_value(text, start) {
        return if is_weak_secret(name, &text[start..end], true) { Ok((start, end)) } else { Err(end) };
    }
    if opening_quote_len(&bytes[start..]) > 0 {
        return Err(start);
    }
    let Some(word_end) = parse_assignment_value(text, start) else { return Err(start) };
    if opens_placeholder(&text[start..]) {
        return Err(word_end);
    }
    // In lower case such a name is often one of code, and only a value like a secret goes.
    let end = if is_password && is_constant_name(name) { Some(word_end) } else { generated_value_end(text, start) };
    match end {
        Some(end) if is_weak_secret(name, &text[start..end], false) => Ok((start, end)),
        _ => Err(word_end),
    }
}

/// Start of the value of the name at `at..name_end`, on the same line.
fn weak_value_start(text: &str, at: usize, name_end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    typed_value_start(text, name_end)
        .or_else(|| quoted_name_value_start(bytes, at, name_end, false))
        .or_else(|| set_name_value_start(bytes, at, name_end))
        .or_else(|| separated_value_start(bytes, name_end).map(|(start, _)| start))
        .filter(|&start| start < bytes.len() && !bytes[name_end..start].contains(&b'\n'))
        .map(|start| skip_string_prefix(bytes, start))
}

/// The value of a name that ends in `pwd`: `MYSQL_PWD=...`. A path, a variable, a command and a
/// marker are kept up to the first of `;`, `&`, `,` and `|`, and the word is read on from there.
/// Any other value is judged as a whole word, as behind `DB_PASS`: it can hold these characters.
fn pwd_name_value(text: &str, at: usize) -> Result<(usize, usize), usize> {
    // How far the word of a name that is not in capitals is read, which can be done for each name in it.
    const MAX_WORD: usize = 128;
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let name_end = run_end(bytes, at, is_ident_char);
    let name = &bytes[at..name_end];
    if name.eq_ignore_ascii_case(b"name") {
        return value_beside_pwd_name(text, at);
    }
    // `MYSQL_PWD= mysql`: an empty value for a command.
    if !ends_in_pwd(name) || matches!(bytes[name_end..], [b'=', b' ' | b'\t', ..]) {
        return Err(name_end);
    }
    let Some(start) = weak_value_start(text, at, name_end) else { return Err(name_end) };
    if let Some((start, end)) = quoted_value(text, start) {
        return if is_weak_secret(name, &text[start..end], true) { Ok((start, end)) } else { Err(end) };
    }
    let is_in_word = |b: u8| !b.is_ascii_whitespace() && b != b'"' && b != b'\'';
    let part_end = run_end(bytes, start, |b| is_in_word(b) && !is_joint(b));
    let part = &text[start..part_end];
    let is_variable = part.starts_with('$') && is_placeholder(part);
    if marker_len(part) == Some(part.len()) || starts_with_path(part) || is_variable || opens_placeholder(&text[start..]) {
        return Err(part_end);
    }
    let is_constant = is_constant_name(name);
    let near = if is_constant { text } else { &text[..text.floor_char_boundary(start + MAX_WORD)] };
    let mut end = start;
    let is_marked = loop {
        end = run_end(near.as_bytes(), end, |b| is_in_word(b) && b != b'[');
        if !near[end..].starts_with('[') {
            break false;
        }
        if marker_len(&text[end..]).is_some() {
            break true;
        }
        end += 1;
    };
    if is_marked {
        let word_end = run_end(near.as_bytes(), end, is_in_word);
        end = end_before_marked_name(text, start, end, word_end).unwrap_or(if is_constant { word_end } else { end });
    }
    if is_constant {
        // Code behind a password does not make it code: `FAKEhorse;f(x)`.
        let is_secret = is_weak_secret(name, &text[start..end], false)
            || !part.contains(['(', '<']) && is_weak_secret(name, part, false);
        return if is_secret { Ok((start, end)) } else { Err(end) };
    }
    let is_cut = end == near.len() && end < text.len();
    let generated = |end: usize| {
        generated_value_end(&text[..end], start).filter(|&end| is_weak_secret(name, &text[start..end], false))
    };
    let whole = if is_cut { None } else { generated(end) };
    whole.or_else(|| generated(part_end)).map(|end| (start, end)).ok_or(part_end)
}

/// Whether `b` can join two assignments or commands in one word.
fn is_joint(b: u8) -> bool {
    matches!(b, b';' | b'&' | b',' | b'|')
}

/// Where the value at `start..end` ends if the marker at `marker` is the value of another name of a
/// secret joined to it: before the `;` in `FAKE;DB_PASS=<marker>`. The marker must end the value, as
/// more text behind it can be a part of the password.
fn end_before_marked_name(text: &str, start: usize, marker: usize, end: usize) -> Option<usize> {
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let behind = marker + marker_len(&text[marker..])?;
    if !text.get(behind..end)?.bytes().all(|b| matches!(b, b')' | b'}')) {
        return None;
    }
    let before = text[start..marker].strip_suffix(['=', ':'])?;
    let value = before.trim_end_matches(|c: char| c.is_ascii() && is_ident_char(c as u8));
    let is_known = names_a_secret(&before.as_bytes()[value.len()..]);
    let value = value.trim_ascii_end();
    let first = value.trim_end_matches(|c: char| c.is_ascii() && is_joint(c as u8));
    (is_known && first.len() < value.len()).then_some(start + first.len())
}

/// Start of the value behind a common type: `db_pass: &str = "..."`.
fn typed_value_start(text: &str, name_end: usize) -> Option<usize> {
    let rest = text[name_end..].strip_prefix(':')?.trim_start_matches([' ', '&']);
    let word = &rest[..rest.find(|c| !is_word_char(c)).unwrap_or(rest.len())];
    if is_type_name(word) { annotated_value_start(text, name_end) } else { None }
}

/// Start and end of the text in the quotes at `start`, if they open a string.
fn quoted_value(text: &str, start: usize) -> Option<(usize, usize)> {
    let quote = opening_quote_len(&text.as_bytes()[start..]);
    if quote == 0 || !quote_opens(&text[start + quote..], false) {
        return None;
    }
    let end = quoted_value_end(text, start, quote == 2)?;
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    Some((start + quote, end - quote))
}

/// The value in `name: DB_PASSWORD` and `value: ...`, on the next line or behind a comma, as for
/// the variables of a container in Kubernetes.
fn value_beside_name(text: &str, at: usize) -> Result<(usize, usize), usize> {
    value_beside(text, at, names_a_secret, false)
}

fn names_a_secret(name: &[u8]) -> bool {
    has_secret_keyword(name) || names_a_password(name) || names_a_key(name)
}

/// The same for a name that ends in `pwd`. What another rule has replaced stays.
fn value_beside_pwd_name(text: &str, at: usize) -> Result<(usize, usize), usize> {
    let (start, end) = value_beside(text, at, ends_in_pwd, true)?;
    let marker = text[start..end].find("[REDACTED:").map(|len| start + len);
    if marker == Some(start) {
        return Err(end);
    }
    Ok((start, marker.and_then(|marker| end_before_marked_name(text, start, marker, end)).unwrap_or(end)))
}

/// With `reads_on` a value that is kept is looked at again: a directory can have an assignment behind it.
fn value_beside(text: &str, at: usize, is_known: impl Fn(&[u8]) -> bool, reads_on: bool) -> Result<(usize, usize), usize> {
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let name_end = run_end(bytes, at, is_ident_char);
    if !bytes[at..name_end].eq_ignore_ascii_case(b"name") {
        return Err(name_end);
    }
    let is_blank = |b: u8| matches!(b, b' ' | b'\t');
    let member_value = |at: usize| {
        let colon = run_end(bytes, at + opening_quote_len(&bytes[at..]), is_blank);
        (bytes.get(colon) == Some(&b':')).then(|| run_end(bytes, colon + 1, is_blank))
    };
    let Some(start) = member_value(name_end) else { return Err(name_end) };
    let start = start + opening_quote_len(&bytes[start..]);
    let end = run_end(bytes, start, is_ident_char);
    let name = &bytes[start..end];
    if !is_known(name) {
        return Err(start.max(name_end));
    }
    let separator = end + opening_quote_len(&bytes[end..]);
    let blanks_end = run_end(bytes, separator, is_blank);
    let has_comment = blanks_end > separator && bytes.get(blanks_end) == Some(&b'#');
    let separator = if has_comment { run_end(bytes, blanks_end, |b| b != b'\n') } else { separator };
    // A comment is not read again. The other forms look for secrets in it.
    let end = if has_comment { separator } else { end };
    let next = run_end(bytes, separator, |b| b == b',' || b.is_ascii_whitespace());
    let is_in_braces = bytes[separator..next].contains(&b',');
    if !is_in_braces && !bytes[separator..next].contains(&b'\n') {
        return Err(end);
    }
    let member = next + opening_quote_len(&bytes[next..]);
    let member_end = run_end(bytes, member, is_ident_char);
    let start = member_value(member_end).filter(|_| bytes[member..member_end].eq_ignore_ascii_case(b"value"));
    let Some(start) = start else { return Err(end) };
    let (start, end) = quoted_value(text, start).unwrap_or_else(|| {
        let is_end = |b: u8| b == b'\n' || is_in_braces && matches!(b, b',' | b'}');
        let line = &text[start..run_end(bytes, start, |b| !is_end(b))];
        (start, start + without_comment(line).len())
    });
    let is_open_quote = opening_quote_len(&bytes[start..]) > 0;
    let next = if reads_on { start } else { end };
    if !is_open_quote && is_weak_secret(name, &text[start..end], true) { Ok((start, end)) } else { Err(next) }
}

/// Whether `value` of `name` can be a secret. The name of a key alone says little: the value must
/// look generated, and unless the name says more also random (`STORAGE_KEY = "app-theme-v2"`).
fn is_weak_secret(name: &[u8], value: &str, is_quoted: bool) -> bool {
    const MIN_PART: usize = 8;
    let looks_generated = generated_value_end(value, 0) == Some(value.len());
    if is_placeholder(value) || is_one_of(value.as_bytes(), &["true", "false", "null", "none"]) {
        return false;
    }
    if has_secret_keyword(name) {
        return !(is_number(value) && names_an_amount(name));
    }
    if !is_quoted && is_expression(name, value) {
        return false;
    }
    if ends_in_pwd(name) {
        return !starts_with_path(value);
    }
    if !names_a_password(name) {
        return looks_generated && (names_a_secret_key(name) || looks_random(value.as_bytes(), MIN_PART));
    }
    true
}

/// Whether the bare `value` of `name` reads as code: a call, a type, a path, or a variable of the
/// same name, as in `private_key: pkcs1::PrivateKey<'_>` and `db_pass=self.db_pass`.
fn is_expression(name: &[u8], value: &str) -> bool {
    let code = value.trim_end_matches([',', ';', ')']);
    let is_call = code.ends_with(['(', '[']) || code.contains('(') && code.len() < value.len();
    let is_generic = code.contains('<') && code.ends_with(['<', '>']);
    is_call || is_generic || code.contains("::") || code.as_bytes().ends_with(name) || is_type_name(code) || is_type(value)
}

/// Whether `name` ends in the word `pass` behind another word: `DB_PASS`, `dbPass`. Not
/// `render_pass` or `TEST_PASS`, which are steps and results.
fn names_a_password(name: &[u8]) -> bool {
    const STEPS: [&str; 27] = [
        "render", "compute", "shadow", "depth", "color", "blur", "main", "first", "second", "third", "last", "next", "final", "single",
        "multi", "one", "two", "per", "num", "low", "high", "band", "forward", "backward", "by", "test", "tests",
    ];
    let (rest, last) = split_last_word(name);
    is_one_of(last, &["pass"]) && !rest.is_empty() && !is_one_of(split_last_word(rest).1, &STEPS)
}

/// Whether `name` ends in the word `pwd` behind another word: `MYSQL_PWD`, `dbPwd`. Not `PWD` or
/// `OLDPWD`. It can also be the name of a directory: `INIT_PWD`.
fn ends_in_pwd(name: &[u8]) -> bool {
    let (rest, last) = split_last_word(name);
    is_one_of(last, &["pwd"]) && !rest.is_empty()
}

/// Whether `value` starts like a path, also behind a variable, or like a command that prints one:
/// `/a`, `~/a`, `$HOME/a`, `${PWD}/a`, `` `pwd` ``. Unlike `is_reference` this does
/// not ask whether it can be base64.
fn starts_with_path(value: &str) -> bool {
    let after_variable = value.strip_prefix('$').map(|name| match name.strip_prefix('{') {
        Some(name) => name.trim_start_matches(is_word_char).trim_start_matches('}'),
        None => name.trim_start_matches(|c| is_word_char(c) && !c.is_ascii_lowercase()),
    });
    after_variable.unwrap_or(value).starts_with('/') || ["./", "../", "~/", "`"].iter().any(|start| value.starts_with(start))
}

/// Whether `name` can be that of a secret key: a constant such as `STRIPE_KEY` unless the word
/// before `KEY` says otherwise, or another name with a word that says so.
fn names_a_key(name: &[u8]) -> bool {
    const OTHER_KEYS: [&str; 26] = [
        "primary", "foreign", "public", "publishable", "pub", "sort", "partition", "cache", "index", "unique", "group", "row", "range",
        "hash", "object", "s3", "map", "dict", "lookup", "routing", "message", "event", "host", "registry", "idempotency", "monkey",
    ];
    const MAYBE_SECRET: [&str; 5] = ["account", "deploy", "service", "session", "storage"];
    word_before_key(name).is_some_and(|word| {
        is_constant_name(name) && !is_one_of(word, &OTHER_KEYS) || is_one_of(word, &MAYBE_SECRET) || names_a_secret_key(name)
    })
}

/// Whether `name` says that the key is secret: `private_key`, `SIGNING_KEY`.
fn names_a_secret_key(name: &[u8]) -> bool {
    const SECRET_KEYS: [&str; 11] =
        ["private", "encryption", "encrypt", "decryption", "signing", "master", "auth", "license", "jwt", "hmac", "webhook"];
    word_before_key(name).is_some_and(|word| is_one_of(word, &SECRET_KEYS))
}

/// The word before `key` in a name that ends in it.
fn word_before_key(name: &[u8]) -> Option<&[u8]> {
    let (rest, last) = split_last_word(name);
    let word = split_last_word(rest).1;
    (is_one_of(last, &["key"]) && !word.is_empty()).then_some(word)
}

/// Whether `name` is written like a constant or a variable of the environment: `DB_PASS`.
fn is_constant_name(name: &[u8]) -> bool {
    name.contains(&b'_') && name.iter().all(|b| is_word_byte(*b) && !b.is_ascii_lowercase())
}

/// The password of an entry of `.netrc`: `machine <host> login <name> password <password>`,
/// also over several lines. Prose has the same words, so the host must look like one, or the
/// entry must start its line and have a `login`.
fn netrc_password(text: &str, at: usize) -> Result<(usize, usize), usize> {
    // `login`, `account` and `port` can stand before the password.
    const MAX_MEMBERS: usize = 4;
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let first_end = run_end(bytes, at, is_ident_char);
    let is_blank = |b: u8| b.is_ascii_whitespace();
    let next_word = |at: usize| {
        let start = run_end(bytes, at, is_blank);
        (start, run_end(bytes, start, |b| !is_blank(b) && !matches!(b, b'"' | b'\'' | b'\\')))
    };
    let starts_line = || matches!(text[..at].trim_end_matches([' ', '\t']).as_bytes().last(), None | Some(b'\n'));
    let (mut pos, mut is_entry) = match &bytes[at..first_end] {
        b"machine" => {
            let (host, host_end) = next_word(first_end);
            (host_end, bytes[host..host_end].contains(&b'.') || &bytes[host..host_end] == b"localhost")
        }
        b"default" => (first_end, false),
        _ => return Err(first_end),
    };
    if !is_entry && !starts_line() {
        return Err(first_end);
    }
    for _ in 0..MAX_MEMBERS {
        let (word, word_end) = next_word(pos);
        match &bytes[word..word_end] {
            b"password" if is_entry => {
                let start = run_end(bytes, word_end, is_blank);
                let (start, end) = quoted_value(text, start).unwrap_or_else(|| next_word(word_end));
                let is_joined = start == word_end;
                return if is_joined || is_placeholder(&text[start..end]) { Err(first_end) } else { Ok((start, end)) };
            }
            member @ (b"login" | b"account" | b"port") => {
                is_entry |= member == b"login";
                pos = next_word(word_end).1;
            }
            _ => break,
        }
    }
    Err(first_end)
}

/// The password of a line of `.pgpass`: `host:port:database:user:<password>`. The port has
/// at least four digits or is `*`, which tells it from the line of a source file.
fn pgpass_password(text: &str, at: usize) -> Result<(usize, usize), usize> {
    const FIELDS: usize = 5;
    const PORT_DIGITS: std::ops::RangeInclusive<usize> = 4..=5;
    let bytes = text.as_bytes();
    let is_end = |b: u8| b.is_ascii_whitespace() || matches!(b, b'"' | b'\'');
    if is_end(bytes[at]) || at > 0 && !is_end(bytes[at - 1]) {
        return Err(at + 1);
    }
    let end = run_end(bytes, at, |b| !is_end(b));
    let fields: Vec<&str> = text[at..end].splitn(FIELDS, ':').collect();
    let [host, port, database, user, password] = fields[..] else { return Err(end) };
    let is_name = |field: &str| field == "*" || !field.is_empty() && field.bytes().all(is_ident_char);
    let is_port = port == "*" || PORT_DIGITS.contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit());
    // An address of IPv6 has such fields too.
    let is_address = text[at..end].bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
    // On macOS `/etc/passwd` has `*` for the password, before the numbers of the user and group.
    let is_number = |field: &str| field.trim_start_matches('-').bytes().all(|b| b.is_ascii_digit());
    let is_account = port == "*" && is_number(database) && is_number(user);
    let is_entry = is_port && !is_address && !is_account && [host, database, user].into_iter().all(is_name) && !names_a_source_file(host.as_bytes());
    if is_entry && !is_placeholder(password) { Ok((end - password.len(), end)) } else { Err(end) }
}

/// The password joined to the `-p` of a client of MySQL or MariaDB: `mysql -u root -p<password>`.
/// Other programs have a `-p` too, so the option must belong to the same command.
fn mysql_password(text: &str, at: usize) -> Result<(usize, usize), usize> {
    const MAX_PORT_DIGITS: usize = 5;
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) || !is_ident_char(bytes[at]) {
        return Err(at + 1);
    }
    let name_end = run_end(bytes, at, is_ident_char);
    let name = &bytes[at..name_end];
    let is_client = (name.starts_with(b"mysql") || name.starts_with(b"mariadb")) && !name.contains(&b'.');
    if !is_client || !matches!(bytes.get(name_end), Some(b' ' | b'\t')) {
        return Err(name_end);
    }
    let option = option_before(&text[..at]);
    if matches!(option, "--name" | "-name" | "-iname") {
        return Err(name_end);
    }
    // `docker run --network mysql -p3306`: a port.
    let is_host = matches!(option, "-h" | "--hostname" | "--link" | "--net" | "--network" | "--network-alias");
    let is_port = |value: &str| is_host && value.len() <= MAX_PORT_DIGITS && value.bytes().all(|b| b.is_ascii_digit());
    let mut quote = None;
    let mut pos = name_end;
    while pos < bytes.len() {
        #[cfg(test)]
        crate::test_cost::charge(1);
        match bytes[pos] {
            b'\n' => break,
            // Also a line that goes on below.
            b'\\' => pos += 1,
            b if quote == Some(b) => quote = None,
            b @ (b'"' | b'\'') if quote.is_none() => quote = Some(b),
            b';' | b'|' | b'&' if quote.is_none() => break,
            b' ' | b'\t' if quote.is_none() && bytes[pos + 1..].starts_with(b"-p") => {
                let start = pos + b" -p".len();
                let (start, end) = shell_word(bytes, start);
                if is_mysql_password(text, start, end) && !is_port(&text[start..end]) {
                    return Ok((start, end));
                }
            }
            _ => {}
        }
        pos += 1;
    }
    Err(pos.min(bytes.len()))
}

/// The option whose value can be the word that starts or goes on behind `before`:
/// `docker run --name mysql`, `--name=mysql`. Empty without one.
fn option_before(before: &str) -> &str {
    let word_start = before.rfind(|c: char| c.is_ascii_whitespace()).map_or(0, |at| at + 1);
    let previous = before[..word_start].trim_end_matches([' ', '\t']);
    let previous = previous.rsplit(|c: char| c.is_ascii_whitespace()).next().unwrap_or_default();
    #[cfg(test)]
    crate::test_cost::charge(before.len() - word_start + previous.len());
    let option = before[word_start..].strip_suffix('=').unwrap_or(previous);
    if option.starts_with('-') { option } else { "" }
}

/// The text in the quotes at `start`, or the word of a shell there.
fn shell_word(bytes: &[u8], start: usize) -> (usize, usize) {
    let quote = bytes.get(start).copied().filter(|b| matches!(b, b'"' | b'\''));
    let start = start + usize::from(quote.is_some());
    let mut end = start;
    while let Some(&b) = bytes.get(end) {
        let is_end = match quote {
            Some(quote) => b == quote || b == b'\n',
            None => b.is_ascii_whitespace() || b"\"'`;|&()<>".contains(&b),
        };
        if is_end {
            break;
        }
        // An escaped character belongs to the word.
        end += if b == b'\\' && quote != Some(b'\'') && bytes.get(end + 1).is_some_and(u8::is_ascii) { 2 } else { 1 };
    }
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    (start, end)
}

/// Whether the text at `start..end` behind `-p` is a password: no variable, no ports as for
/// `docker run`, and no option of `find`.
fn is_mysql_password(text: &str, start: usize, end: usize) -> bool {
    let value = &text[start..end];
    let is_variable = value.starts_with('$') && !text[..start].ends_with('\'');
    let is_ports = value.contains(':') && is_position(value);
    value.chars().nth(MIN_SECRET_CHARS - 1).is_some()
        && !is_variable
        && !is_ports
        && !is_placeholder(value)
        && !matches!(value, "rint" | "rint0" | "rintf" | "rune")
}

/// How far the end of a string in quotes is looked for.
const MAX_QUOTED: usize = 4096;

/// A word of a shell command.
struct Word {
    start: usize,
    end: usize,
    /// The quote that is around all of it, and the length of its opening: `"` or `\"`.
    quote: Option<(u8, usize)>,
}

/// Why a command cannot be read further: the next one of the same program starts here.
struct NextCommand(usize);

/// Whether `bytes[at..]` starts the command `name`, with arguments behind it.
fn starts_command(bytes: &[u8], at: usize, name: &[u8]) -> bool {
    bytes[at..].starts_with(name)
        && at_word_start(bytes, at)
        && matches!(bytes.get(at + name.len()), Some(b' ' | b'\t'))
}

/// Start of the next word of the command at `at`, unless it ends before one. Lines can be
/// joined with `\`.
fn next_word(bytes: &[u8], mut at: usize) -> Option<usize> {
    #[cfg(test)]
    let from = at;
    let found = loop {
        match bytes.get(at) {
            Some(b' ' | b'\t' | b'\r') => at += 1,
            Some(b'\\') if line_break_len(bytes, at + 1).is_some() => at += 1 + line_break_len(bytes, at + 1).unwrap_or(0),
            None | Some(b'\n' | b';' | b'|' | b'&') => break None,
            Some(_) => break Some(at),
        }
    };
    #[cfg(test)]
    crate::test_cost::charge(at - from);
    found
}

/// The word that starts at `start`, with its strings in quotes and its substitutions. It ends
/// before a quote that closes a string around the command: `sh -c 'curl -u a:b'`.
fn command_word(bytes: &[u8], start: usize, program: &[u8]) -> Result<Word, NextCommand> {
    let mut at = start;
    let mut depth = 0usize;
    let mut quote = None;
    // A quote right behind a word closes the string around the command.
    if matches!(bytes.get(start), Some(b'"' | b'\'')) && !bytes[..start].last().is_none_or(u8::is_ascii_whitespace) {
        return Ok(Word { start, end: start, quote });
    }
    while let Some(&b) = bytes.get(at) {
        #[cfg(test)]
        crate::test_cost::charge(1);
        if at > start && starts_command(bytes, at, program) {
            return Err(NextCommand(at));
        }
        let escaped = b == b'\\' && matches!(bytes.get(at + 1), Some(b'"' | b'\''));
        match b {
            b'"' | b'\'' | b'\\' if b != b'\\' || escaped => {
                let open = 1 + usize::from(escaped);
                let q = bytes[at + open - 1];
                // Inside the word a quote before a blank is the end of a string around it.
                let opens = at == start
                    || matches!(bytes[at - 1], b':' | b'=')
                    || bytes.get(at + open).is_some_and(|&next| !next.is_ascii_whitespace() && !b";|&)`".contains(&next));
                let close = if opens { string_end(bytes, at + open, q, escaped, program)? } else { None };
                match close {
                    Some(close) => {
                        if at == start && ends_word(bytes, close + open) {
                            quote = Some((q, open));
                        }
                        at = close + open;
                    }
                    // Cut off: all of the line belongs to it.
                    None if at == start => {
                        return Ok(Word { start, end: cut_off_end(bytes, at), quote: Some((q, open)) });
                    }
                    // `'it'\''s'`
                    None if escaped && opens => at += open,
                    None => break,
                }
                continue;
            }
            b'\\' if line_break_len(bytes, at + 1).is_some() => break,
            b'\\' => at += 1,
            b'$' if matches!(bytes.get(at + 1), Some(b'(' | b'{')) => {
                depth += 1;
                at += 1;
            }
            b')' | b'}' if depth > 0 => depth -= 1,
            b'\n' => break,
            b' ' | b'\t' | b'\r' | b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' | b'`' if depth == 0 => break,
            _ => {}
        }
        at += 1;
    }
    // A character behind `\` can have more than one byte.
    Ok(Word { start, end: char_end(bytes, at.min(bytes.len())), quote })
}

/// Where a string ends that opens at `at` and is cut off before its closing quote.
fn cut_off_end(bytes: &[u8], at: usize) -> usize {
    char_end(bytes, line_end(bytes, at).min(at + MAX_QUOTED))
}

/// What is inside the string that opens right behind `word` and is cut off, and whether its quote
/// is `'`: `-p"passw`. `command_word` ends a word there only when that quote is not closed. The
/// quote can also close a string around the command, with `}` or a mark such as `, ` behind it.
fn cut_off_behind(bytes: &[u8], word: &Word) -> Option<(usize, usize, bool)> {
    let q = *bytes.get(word.end).filter(|&&b| word.quote.is_none() && matches!(b, b'"' | b'\''))?;
    let start = word.end + 1;
    let closes = match bytes.get(start)? {
        b',' | b'.' | b':' | b'!' | b'?' => bytes.get(start + 1).is_none_or(u8::is_ascii_whitespace),
        b => b.is_ascii_whitespace() || b";|&)}]`".contains(b),
    };
    (!closes).then(|| (start, cut_off_end(bytes, word.end), q == b'\''))
}

/// `at`, or the end of the character it is inside.
fn char_end(bytes: &[u8], at: usize) -> usize {
    at + bytes[at..].iter().take_while(|&&b| b & 0xc0 == 0x80).count()
}

/// Where the quote `q` closes the string that goes on at `from`, if it does so nearby.
fn string_end(bytes: &[u8], from: usize, q: u8, escaped: bool, program: &[u8]) -> Result<Option<usize>, NextCommand> {
    let mut at = from;
    while at < bytes.len() && at - from < MAX_QUOTED {
        #[cfg(test)]
        crate::test_cost::charge(1);
        if starts_command(bytes, at, program) {
            return Err(NextCommand(at));
        }
        match bytes[at] {
            b'\\' if escaped && bytes.get(at + 1) == Some(&q) => return Ok(Some(at)),
            b'\\' if q == b'"' => at += 1,
            b if b == q && !escaped => return Ok(Some(at)),
            _ => {}
        }
        at += 1;
    }
    Ok(None)
}

fn ends_word(bytes: &[u8], at: usize) -> bool {
    bytes.get(at).is_none_or(|&b| b.is_ascii_whitespace() || b";|&<>()`\"'\\".contains(&b))
}

/// What is inside the quote around `word`, or all of it, and whether that quote is `'`.
fn unquoted(bytes: &[u8], word: &Word) -> (usize, usize, bool) {
    let Some((q, open)) = word.quote else { return (word.start, word.end, false) };
    let start = word.start + open;
    (start, closing_start(bytes, start, word.end, (q, open)).unwrap_or(word.end), q == b'\'')
}

/// Where the quote `q` at the end of `start..end` starts, if there is one. Behind an opening `\"`
/// (`open` is 2) that can be a bare `"`: a tool cut off the command, and the string around it ends.
fn closing_start(bytes: &[u8], start: usize, end: usize, (q, open): (u8, usize)) -> Option<usize> {
    let body = bytes[start..end].strip_suffix(&[q])?;
    let backslashes = body.iter().rev().take_while(|&&b| b == b'\\').count();
    #[cfg(test)]
    crate::test_cost::charge(backslashes);
    // In `"` two of them are one that is escaped itself.
    let is_escaped = open == 2 && if q == b'"' { backslashes % 2 == 1 } else { backslashes > 0 };
    Some(end - if is_escaped { 2 } else { 1 })
}

/// The password in `user:password` at `start..end`, and whether it is in single quotes.
fn password_of_pair(text: &str, start: usize, end: usize, mut is_single: bool) -> Option<(usize, usize, bool)> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut at = start;
    let colon = loop {
        if at >= end {
            return None;
        }
        match bytes[at] {
            // Not the colon in a marker or in `${USER:-admin}`.
            b'[' => at += marker_len(&text[at..]).map_or(0, |len| len - 1),
            b'$' if matches!(bytes.get(at + 1), Some(b'(' | b'{')) => depth += 1,
            b')' | b'}' => depth = depth.saturating_sub(1),
            b':' if depth == 0 => break at,
            _ => {}
        }
        at += 1;
    };
    #[cfg(test)]
    crate::test_cost::charge(at - start);
    let (mut start, mut end) = (colon + 1, end);
    // `user:"password"`
    let open = opening_quote_len(&bytes[start..end]);
    if open > 0 {
        let q = bytes[start + open - 1];
        if let Some(close) = closing_start(bytes, start + open, end, (q, open)) {
            is_single = q == b'\'';
            (start, end) = (start + open, close);
        }
    }
    Some((start, end, is_single))
}

/// Whether the argument of an option is a password itself: no variable, and nothing that
/// stands for one that is filled in.
fn is_password(value: &str, is_single: bool) -> bool {
    let is_variable = !is_single
        && value.strip_prefix('$').is_some_and(|name| name.starts_with(|c: char| c == '{' || c == '(' || c.is_ascii_alphabetic() || c == '_'));
    let is_in = |start: &str, end: char| value.starts_with(start) && value.ends_with(end);
    !is_variable
        && !is_in("{", '}')
        && !is_in("<", '>')
        && !opens_placeholder(value)
        && !value.bytes().all(|b| matches!(b, b'*' | b'x' | b'X' | b'.'))
}

/// Adds the password at `start..end`. A string that is cut off covers its line, and the line is
/// still read behind its quote, so a password found there makes that range longer.
fn add_password(text: &str, spans: &mut Vec<Replacement>, (start, end): (usize, usize), is_single: bool) {
    let known = spans.len();
    add_secret_if(text, spans, (start, end), |value| is_password(value, is_single));
    if let [.., last, (start, end, _)] = &mut spans[..]
        && *start < last.1
    {
        (last.0, last.1) = (last.0.min(*start), last.1.max(*end));
        spans.truncate(known);
    }
}

/// What ends the command at `at`, if it started in backticks or brackets.
fn command_closer(bytes: &[u8], at: usize) -> Option<u8> {
    match bytes[..at].last() {
        Some(b'`') => Some(b'`'),
        Some(b'(') => Some(b')'),
        _ => None,
    }
}

/// Whether the option, without its `-`, is `-u` or `-U`, maybe behind flags that take no
/// argument. Returns where an argument joined to it starts in it.
fn curl_user_option(option: &[u8]) -> Option<usize> {
    const FLAGS: &[u8] = b"#012346BfgGiIjJkLlMnNOpqRsSvZa";
    let at = option.iter().position(|&b| !FLAGS.contains(&b))?;
    matches!(option[at], b'u' | b'U').then_some(at + 1)
}

/// `curl -u user:<password>`, also `--user` and the options of a proxy.
fn curl_passwords(text: &str, at: usize, spans: &mut Vec<Replacement>) -> usize {
    const PROGRAM: &[u8] = b"curl";
    let bytes = text.as_bytes();
    if !starts_command(bytes, at, PROGRAM) {
        return at + 1;
    }
    let closer = command_closer(bytes, at);
    let mut pos = at + PROGRAM.len();
    let mut takes_user = false;
    while let Some(start) = next_word(bytes, pos) {
        let word = match command_word(bytes, start, PROGRAM) {
            Ok(word) => word,
            Err(NextCommand(next)) => return next,
        };
        if word.end == word.start {
            if Some(bytes[start]) == closer {
                return start;
            }
            pos = start + 1;
            continue;
        }
        let (mut from, to, is_single) = unquoted(bytes, &word);
        let option = &bytes[from..to];
        let mut is_value = takes_user;
        takes_user = false;
        if !is_value {
            if let Some(long) = [&b"--user="[..], b"--proxy-user="].iter().find(|long| option.starts_with(long)) {
                from += long.len();
                is_value = true;
            } else if option == b"--user" || option == b"--proxy-user" {
                takes_user = true;
            } else if let Some(joined) = option.strip_prefix(b"-").and_then(curl_user_option) {
                from += 1 + joined;
                is_value = from < to;
                takes_user = !is_value;
            }
        }
        if is_value {
            // The argument can have quotes of its own: `--user="a:b"`, `-u'a:b'`.
            let inner = Word { start: from, end: to, quote: quote_around(bytes, from, to) };
            let (from, to, is_single_inside) = unquoted(bytes, &inner);
            if let Some((start, end, is_single)) = password_of_pair(text, from, to, is_single || is_single_inside) {
                add_password(text, spans, (start, end), is_single);
            }
        }
        // `-u"user:passw`, `--user="user:passw`, `-u user:"passw`
        let is_pair = from == to && (is_value || takes_user);
        if is_pair || is_value && bytes[to - 1] == b':' {
            let password = cut_off_behind(bytes, &word).and_then(|(from, to, is_single)| {
                // `sshpass` in this line is read later and can have a password that goes on behind it.
                // What separates it stays, too: a word in front of it would else go on into it.
                let is_separator = |b: &u8| matches!(b, b' ' | b'\t' | b';' | b'|' | b'&');
                let next = (from..to).find(|&at| starts_command(bytes, at, SSHPASS));
                let to = next.map_or(to, |next| next - bytes[from..next].iter().rev().take_while(|b| is_separator(b)).count());
                if is_pair { password_of_pair(text, from, to, is_single) } else { Some((from, to, is_single)) }
            });
            if let Some((start, end, is_single)) = password {
                add_password(text, spans, (start, end), is_single);
            }
        }
        if closer.is_some() && bytes.get(word.end).copied() == closer {
            return word.end;
        }
        pos = word.end;
    }
    pos.max(at + 1)
}

/// The quote around all of `start..end`, if it is one string.
fn quote_around(bytes: &[u8], start: usize, end: usize) -> Option<(u8, usize)> {
    let open = opening_quote_len(&bytes[start..end]);
    if open == 0 {
        return None;
    }
    let q = bytes[start + open - 1];
    let body = &bytes[start + open..end];
    #[cfg(test)]
    crate::test_cost::charge(body.len());
    // `"user":"password"` is two strings.
    let first = body.iter().position(|&b| b == q);
    first.is_some_and(|first| first + 1 + start + open == end || open == 2).then_some((q, open))
}

const SSHPASS: &[u8] = b"sshpass";

/// `sshpass -p <password> ssh host`. Only the options before the command are its own.
fn sshpass_passwords(text: &str, at: usize, spans: &mut Vec<Replacement>) -> usize {
    const PROGRAM: &[u8] = SSHPASS;
    let bytes = text.as_bytes();
    if !starts_command(bytes, at, PROGRAM) {
        return at + 1;
    }
    let mut pos = at + PROGRAM.len();
    // The option whose argument is the next word.
    let mut pending = None;
    while let Some(start) = next_word(bytes, pos) {
        let word = match command_word(bytes, start, PROGRAM) {
            Ok(word) => word,
            Err(NextCommand(next)) => return next,
        };
        if word.end == word.start {
            break;
        }
        pos = word.end;
        let (mut from, to, is_single) = unquoted(bytes, &word);
        let option = match pending.take() {
            Some(option) => option,
            None => {
                let Some(letters) = bytes[from..to].strip_prefix(b"-") else { break };
                let Some(found) = letters.iter().position(|b| !b"ehvV".contains(b)) else { continue };
                if !b"pfdP".contains(&letters[found]) {
                    break;
                }
                from += found + 2;
                if from == to {
                    // `-p"passw`
                    if let Some((start, end, is_single)) = cut_off_behind(bytes, &word).filter(|_| letters[found] == b'p') {
                        add_password(text, spans, (start, end), is_single);
                    }
                    pending = Some(letters[found]);
                    continue;
                }
                letters[found]
            }
        };
        if option == b'p' {
            let inner = Word { start: from, end: to, quote: quote_around(bytes, from, to) };
            let (from, to, is_single_inside) = unquoted(bytes, &inner);
            if from < to {
                add_password(text, spans, (from, to), is_single || is_single_inside);
            }
        }
    }
    pos.max(at + 1)
}

/// `wget --password <password>`, also with `=` and for one protocol or the proxy. Options can stand
/// behind the address, too.
fn wget_passwords(text: &str, at: usize, spans: &mut Vec<Replacement>) -> usize {
    const PROGRAM: &[u8] = b"wget";
    const OPTIONS: [&[u8]; 4] = [b"--password", b"--http-password", b"--ftp-password", b"--proxy-password"];
    let bytes = text.as_bytes();
    if !starts_command(bytes, at, PROGRAM) {
        return at + 1;
    }
    let closer = command_closer(bytes, at);
    let mut pos = at + PROGRAM.len();
    let mut takes_password = false;
    while let Some(start) = next_word(bytes, pos) {
        let word = match command_word(bytes, start, PROGRAM) {
            Ok(word) => word,
            Err(NextCommand(next)) => return next,
        };
        if word.end == word.start {
            if Some(bytes[start]) == closer {
                return start;
            }
            // What is behind a closing quote or a bracket is not the argument of the option.
            takes_password = false;
            pos = start + 1;
            continue;
        }
        pos = word.end;
        let (mut from, to, is_single) = unquoted(bytes, &word);
        let mut is_value = takes_password;
        takes_password = false;
        if !is_value && let Some(rest) = OPTIONS.iter().find_map(|option| bytes[from..to].strip_prefix(*option)) {
            takes_password = rest.is_empty();
            is_value = rest.starts_with(b"=");
            from = to - rest.len() + usize::from(is_value);
        }
        if is_value {
            // Rule 5 has already hidden a value in quotes behind the `=`, unless it is too short.
            let inner = Word { start: from, end: to, quote: quote_around(bytes, from, to) };
            let (start, end, _) = unquoted(bytes, &inner);
            add_password(text, spans, (start, end), is_single);
        }
    }
    pos.max(at + 1)
}

/// A token with a prefix and a fixed shape, also one that looks like a word: Hugging Face has
/// `hf_` and 34 letters or digits, SendGrid `SG.`, 22 characters, `.` and 43 more.
fn shaped_token(text: &str, at: usize) -> Result<(usize, usize), usize> {
    const HF: &[u8] = b"hf_";
    const HF_LEN: usize = 34;
    const SG: &[u8] = b"SG.";
    const SG_PARTS: [usize; 2] = [22, 43];
    let bytes = text.as_bytes();
    if !at_word_start(bytes, at) {
        return Err(at + 1);
    }
    if bytes[at..].starts_with(HF) {
        let start = at + HF.len();
        let end = run_end(bytes, start, |b| b.is_ascii_alphanumeric());
        return if end - start >= HF_LEN && at_word_end(bytes, end) { Ok((at, end)) } else { Err(end) };
    }
    if !bytes[at..].starts_with(SG) {
        return Err(at + 1);
    }
    let is_part = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let dot = at + SG.len() + SG_PARTS[0];
    let end = dot + 1 + SG_PARTS[1];
    #[cfg(test)]
    crate::test_cost::charge(SG_PARTS[0] + SG_PARTS[1]);
    let is_token = end <= bytes.len()
        && bytes[at + SG.len()..dot].iter().all(is_part)
        && bytes[dot] == b'.'
        && bytes[dot + 1..end].iter().all(is_part)
        && !bytes.get(end).is_some_and(is_part);
    if is_token { Ok((at, end)) } else { Err(at + 1) }
}

/// Replaces the value that `find` returns for the start and end of a name.
fn replace_named_values(
    text: &str,
    find: impl Fn(usize, usize) -> Option<(usize, usize)>,
) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut spans: Vec<Replacement> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if !(at_word_start(bytes, i) && is_ident_char(bytes[i])) {
            i += 1;
            continue;
        }
        let key_start = i;
        let key_end = bytes[i..].iter().position(|&b| !is_ident_char(b)).map_or(bytes.len(), |len| i + len);
        i = key_end;
        if let Some((start, end)) = find(key_start, key_end)
            && !is_replaced(&text[start..end])
        {
            add_replacement(&mut spans, (start, end, None));
            if let Some((start, end)) = aws_secret_after_value(bytes, start, end) {
                add_replacement(&mut spans, (start, end, None));
            }
            // A bare value can hold a name whose value starts behind it. In another value
            // only the last name is looked at, which keeps the scan linear.
            if !is_bare(bytes, start) {
                i = last_name_start(bytes, start, end).unwrap_or(end);
            }
        }
    }

    replace_all(text, &spans)
}

/// Start of the last secret name in the value at `start..end`. Its own value can go on
/// behind that one: `` `token`: `password`: hunter2 ``.
fn last_name_start(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let mut rest_end = end;
    while let Some(last) = bytes[start..rest_end].iter().rposition(|&b| is_ident_char(b)) {
        let word_end = start + last + 1;
        let word_start = bytes[start..word_end].iter().rposition(|&b| !is_ident_char(b)).map_or(start, |at| start + at + 1);
        // A marker holds the word `secret` or `token` too.
        let is_marker = bytes[..word_start].ends_with(b"[REDACTED:");
        if !is_marker && has_secret_keyword(&bytes[word_start..word_end]) || is_spaced_key(bytes, word_start, word_end) {
            return Some(word_start);
        }
        rest_end = word_start;
    }
    None
}

/// Whether `other_value` reads the value at `start` as a word.
fn is_bare(bytes: &[u8], start: usize) -> bool {
    !matches!(bytes.get(start), Some(b'"' | b'\'' | b'\\' | b'[' | b'|' | b'>' | b'`'))
}

/// Start of the first secret name in the word at `start..end` whose value was replaced.
fn replaced_name_start(text: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = start;
    while at < end {
        let len = bytes[at..end].iter().take_while(|&&b| is_ident_char(b)).count();
        #[cfg(test)]
        crate::test_cost::charge(len + 1);
        if has_secret_keyword(&bytes[at..at + len])
            && separated_value_start(bytes, at + len).is_some_and(|(value, is_loose)| {
                // With `:=` or `=>` after a blank, all of the word can be the secret.
                let is_apart = at == start && is_loose && bytes[at + len].is_ascii_whitespace();
                !is_apart && marker_len(&text[value..]).is_some() && !text[value..].starts_with(CODE_MARKER)
            })
        {
            return Some(at);
        }
        at += len + 1;
    }
    None
}

/// The value at `start` of a name of rule 7. A bare one ends before a marker, which
/// rule 5 can have left in it.
fn other_value(text: &str, key_start: usize, start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if let Some(end) = triple_quoted_end(text, start) {
        return Some((start, end));
    }
    match bytes.get(start)? {
        b'"' | b'\'' | b'\\' | b'[' | b'|' | b'>' => {
            long_value(text, key_start, start, true).map(|(first, end, _)| (first, end))
        }
        _ => {
            if let Some(end) = joined_secret_end(text, start) {
                return Some((start, end));
            }
            let bare = &text[start..parse_assignment_value(text, start)?];
            let len = bare.find("[REDACTED:").unwrap_or(bare.len());
            let end = start + len;
            let value_end = generated_value_end(&text[..end], start)?;
            // Code in a secret is a part of it.
            let code = if value_end == end && text[end..].starts_with(CODE_MARKER) { marker_len(&text[end..]) } else { None };
            Some((start, value_end + code.unwrap_or(0)))
        }
    }
}

/// End of the bare value at `start` if more text is joined to a secret that another rule
/// removed from it: `hunter2:<secret>`, `<secret>_hunter2`. That text is a part of the
/// secret, but alone it would look like a word of prose or code.
fn joined_secret_end(text: &str, start: usize) -> Option<usize> {
    const BRACKETS: [char; 4] = ['(', '[', '{', '$'];
    let is_joined = |c: char| c.is_ascii_alphanumeric();
    let bytes = text.as_bytes();
    let word_end = parse_assignment_value(text, start)?;
    #[cfg(test)]
    crate::test_cost::charge(word_end - start);
    let secret = start + text[start..word_end].find(SECRET_MARKER)?;
    let before = &text[start..secret];
    // The marker is an argument, stands on another line or is the value of a name.
    if before.contains(BRACKETS)
        || (start..secret).any(|at| is_line_break(bytes, at))
        || replaced_name_start(text, start, secret).is_some()
    {
        return None;
    }
    let secret_end = secret + SECRET_MARKER.len();
    // Not after a comma or a bracket: the marker can also be a string in a list or a call.
    if matches!(bytes.get(secret_end), Some(b'_' | b'-' | b':' | b'=')) {
        let line_end = (secret_end..word_end).find(|&at| is_line_break(bytes, at)).unwrap_or(word_end);
        // A name that starts here still has to show its value.
        let after_end = secret_name_start(bytes, secret_end, line_end).unwrap_or(line_end);
        let after = text[secret_end..after_end].trim_end_matches(['\\', ',', ';', ')', ']', '}']);
        if after.contains(is_joined) && !after.contains(BRACKETS) {
            return Some(secret_end + after.len());
        }
    }
    // The prefix of a string that was removed stands right before it: `Rb"..."`, `r#"..."`.
    let is_prefix = before.len() <= 3 && before.ends_with(|c| is_joined(c) || c == '#');
    (!is_prefix).then_some(secret_end)
}

/// Start of the first word in `bytes[start..end]` that holds the keyword of a secret name,
/// or of the last one if it starts a name with a space (`API key`).
fn secret_name_start(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let is_keyword = |at: &usize| {
        let rest = &bytes[*at..end];
        SECRET_KEYWORDS.iter().any(|word| rest.get(..word.len()).is_some_and(|start| start.eq_ignore_ascii_case(word)))
    };
    let is_spaced = bytes.len() >= end + 4 && is_spaced_key(bytes, end + 1, end + 4);
    let keyword = (start..end).find(is_keyword).or(is_spaced.then_some(end))?;
    Some((start..keyword).rev().find(|&at| !is_word_byte(bytes[at])).map_or(start, |at| at + 1))
}

/// Whether `value`, which looks like a path, starts with an AWS secret access key and
/// goes on: `/<39 characters>:<session token>`. Few slashes tell it from a real path.
fn starts_with_aws_secret(value: &[u8]) -> bool {
    const MAX_SLASHES: usize = 3;
    value.first_chunk::<AWS_SECRET_LEN>().is_some_and(|secret| {
        is_aws_secret(secret) && secret.iter().filter(|&&b| b == b'/').count() <= MAX_SLASHES
    })
}

fn is_aws_secret_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'+')
}

fn is_aws_secret(value: &[u8]) -> bool {
    value.len() == AWS_SECRET_LEN
        && value.iter().all(|&b| is_aws_secret_byte(b))
        && has_mixed_characters(value)
}

fn has_mixed_characters(value: &[u8]) -> bool {
    value.iter().any(u8::is_ascii_uppercase)
        && value.iter().any(u8::is_ascii_lowercase)
        && value.iter().any(u8::is_ascii_digit)
}

/// Whether `value` can be a port or a line and column: `443`, `12:5:`.
fn is_position(value: &str) -> bool {
    const MAX_DIGITS: usize = 5;
    value.bytes().all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.' | b',' | b';' | b')' | b']' | b'}'))
        && value.split(|c: char| !c.is_ascii_digit()).all(|digits| digits.len() <= MAX_DIGITS)
}

/// An AWS secret access key separated from the key id before it only by blanks and
/// punctuation, as in the CSV file of the AWS console, or by a name as well:
/// `AKIA..., sk: <secret>`. Its shape tells it from prose.
fn aws_secret_after(bytes: &[u8], key_end: usize) -> Option<(usize, usize)> {
    let start = key_end + bytes[key_end..].iter().take_while(|b| is_pair_separator(b)).count();
    if start == key_end {
        return None;
    }
    let secret_at = |start: usize| {
        let run = bytes[start..].iter().take(AWS_SECRET_LEN + 1).take_while(|&&b| is_aws_secret_byte(b)).count();
        is_aws_secret(&bytes[start..start + run]).then_some((start, start + run))
    };
    secret_at(start).or_else(|| {
        let name_end = start + bytes[start..].iter().take(MAX_PAIR_NAME).take_while(|&&b| is_ident_char(b)).count();
        let separators = bytes[name_end..].iter().take_while(|b| is_pair_separator(b)).count();
        #[cfg(test)]
        crate::test_cost::charge(separators + MAX_PAIR_NAME);
        let after_name = name_end + separators;
        (name_end > start && is_assignment(&bytes[name_end..after_name])).then(|| secret_at(after_name))?
    })
}

/// The same after the value at `start..end`, if that holds a key id.
fn aws_secret_after_value(bytes: &[u8], start: usize, end: usize) -> Option<(usize, usize)> {
    let separators = bytes[start..end].iter().rev().take_while(|b| is_pair_separator(b)).count();
    let key_end = end - separators;
    let has_key = [AWS_MARKER, GITHUB_MARKER].iter().any(|m| find_literal_cs(&bytes[start..key_end], m.as_bytes()).is_some());
    if has_key { aws_secret_after(bytes, key_end) } else { None }
}

/// The same before the key id at `key_start`, but not before `from`:
/// `<secret> aws_access_key_id=AKIA...`.
fn aws_secret_before(bytes: &[u8], from: usize, key_start: usize) -> Option<(usize, usize)> {
    let separators_before =
        |at: usize| bytes[from..at].iter().rev().take_while(|b| is_pair_separator(b)).count();
    let secret_before = |end: usize| {
        let run = bytes[from..end].iter().rev().take(AWS_SECRET_LEN + 1).take_while(|&&b| is_aws_secret_byte(b)).count();
        is_aws_secret(&bytes[end - run..end]).then_some((end - run, end))
    };
    let separators = separators_before(key_start);
    #[cfg(test)]
    crate::test_cost::charge(separators + AWS_SECRET_LEN);
    if separators == 0 {
        return None;
    }
    let end = key_start - separators;
    secret_before(end).or_else(|| {
        let name = bytes[from..end].iter().rev().take(MAX_PAIR_NAME).take_while(|&&b| is_ident_char(b)).count();
        let separators = separators_before(end - name);
        #[cfg(test)]
        crate::test_cost::charge(separators + MAX_PAIR_NAME);
        let is_name = name > 0 && separators > 0 && is_assignment(&bytes[end..key_start]);
        is_name.then(|| secret_before(end - name - separators))?
    })
}

fn is_assignment(separators: &[u8]) -> bool {
    separators.iter().any(|b| matches!(b, b':' | b'='))
}

fn is_pair_separator(b: &u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b':' | b'=' | b',' | b'|' | b'"' | b'\'' | b'\\')
}

/// Whether the word at `start..end` is the `key` of a name written with a space:
/// `API key`, `Secret Access Key`.
fn is_spaced_key(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes[start..end].eq_ignore_ascii_case(b"key")
        && [b"api ".as_slice(), b"access ", b"secret "].iter().any(|word| {
            start.checked_sub(word.len()).is_some_and(|at| {
                at_word_start(bytes, at) && bytes[at..start].eq_ignore_ascii_case(word)
            })
        })
}

/// The value of the spaced name at `key_start..key_end`, in quotes or not. Such a name
/// is often prose, so a quote that closes a string is no value, nor is an address,
/// unless it holds a user name and a password.
fn spaced_name_value(text: &str, key_start: usize, key_end: usize, first_unread: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let start = quoted_name_value_start(bytes, key_start, key_end, true)
        .or_else(|| separated_value_start(bytes, key_end).map(|(start, _)| start))
        .filter(|&start| start >= first_unread)?;
    let quote = opening_quote_len(&bytes[start..]);
    if quote > 0 && !quote_opens(&text[start + quote..], false) && !is_triple_quote(bytes, start) {
        return None;
    }
    let (start, end) = other_value(text, key_start, start)?;
    let value = &text[start..end];
    (quote > 0 || !is_address(value)).then_some((start, end))
}

fn is_address(value: &str) -> bool {
    value.starts_with("arn:") || value.contains("://") && !value.contains('@')
}

/// Where the value starts after a name with a type annotation: `password: str = "..."`,
/// `token: Dict[str, str] = ...`. Rule 5 can have replaced the start of the type. The
/// prefix of a string is skipped: `b"..."`, `&["..."]`.
fn annotated_value_start(text: &str, key_end: usize) -> Option<usize> {
    const MAX_LEN: usize = 128;
    let bytes = text.as_bytes();
    let first = skip_whitespace(bytes, key_end);
    let first = match bytes[first..] {
        [b':', b':' | b'=', ..] => return None,
        [b':', ..] => first + 1 + bytes[first + 1..].iter().take_while(|&&b| b == b' ').count(),
        _ => return None,
    };
    let marker_end = first + marker_len(&text[first..]).unwrap_or(0);
    // What is left of `&'static str`.
    let is_str = marker_end > first && bytes[marker_end..].starts_with(b" str");
    let mut at = if is_str { marker_end + b" str".len() } else { marker_end };
    // After a comma or a second word only a closing bracket shows that the type goes on,
    // and that this is no other parameter or prose.
    let mut is_open = false;
    while at < bytes.len().min(marker_end + MAX_LEN) {
        #[cfg(test)]
        crate::test_cost::charge(1);
        match bytes[at] {
            b'=' => {
                let is_assignment = at > first && !is_open && !matches!(bytes.get(at + 1), Some(b'=' | b'>'));
                return is_assignment.then(|| skip_string_prefix(bytes, skip_whitespace(bytes, at + 1)));
            }
            b',' => is_open = true,
            // Only in an array: `[u8; 32]`.
            b';' => {
                if marker_end == first && !bytes[first..at].contains(&b'[') {
                    return None;
                }
                is_open = true;
            }
            b']' | b'>' | b')' => is_open = false,
            b':' if bytes[at + 1..].starts_with(b":") => at += 1,
            b' ' if bytes.get(at + 1).is_some_and(|&b| is_word_byte(b)) => {
                is_open |= at > first && !bytes[first..at].ends_with(b"|") && !bytes[first..at].ends_with(b"&'static");
            }
            b' ' | b'[' | b'<' | b'(' | b'|' | b'&' | b'?' | b'.' => {}
            b'\'' if bytes[..at].ends_with(b"&") => {}
            b if is_word_byte(b) => {}
            _ => return None,
        }
        at += 1;
    }
    None
}

fn skip_string_prefix(bytes: &[u8], start: usize) -> usize {
    const MAX_LETTERS: usize = 2;
    const MAX_HASHES: usize = 3;
    let borrowed = start + usize::from(bytes.get(start) == Some(&b'&'));
    let letters = bytes[borrowed..].iter().take(MAX_LETTERS).take_while(|b| b.is_ascii_alphabetic()).count();
    let hashes = bytes[borrowed + letters..].iter().take(MAX_HASHES).take_while(|&&b| b == b'#').count();
    let end = borrowed + letters + hashes;
    let is_prefix = opening_quote_len(&bytes[end..]) > 0 || end == start + 1 && bytes.get(end) == Some(&b'[');
    if is_prefix { end } else { start }
}

/// The value of a name in bold, italics or backticks, as in Markdown: `**password:** ...`,
/// `**password**: ...`, ``**`password`** = ...``, `` `password`: ... `` or
/// `` `password:` ... ``. Prose often follows such a name, so a bare word goes only if it
/// holds a digit or stands alone on its line.
fn emphasized_name_value(text: &str, key_start: usize, key_end: usize, first_unread: usize) -> Option<(usize, usize)> {
    const MAX_MARKS: usize = 3;
    let bytes = text.as_bytes();
    let marks = |at: usize| bytes[at..].iter().take(MAX_MARKS).take_while(|b| matches!(b, b'*' | b'_')).count();
    let is_code = bytes.get(key_end) == Some(&b'`');
    let name_end = key_end + usize::from(is_code);
    let before = marks(name_end);
    let marks_end = name_end + before;
    let blanks = if is_code || before > 0 { bytes[marks_end..].iter().take_while(|&&b| b == b' ').count() } else { 0 };
    #[cfg(test)]
    crate::test_cost::charge(blanks + 1);
    let separator = marks_end + blanks;
    // `token *= 2` is code.
    if !(bytes.get(separator) == Some(&b':') || bytes.get(separator) == Some(&b'=') && (is_code || before > 1)) {
        return None;
    }
    let is_colon_in_code = before == 0 && bytes.get(separator + 1) == Some(&b'`');
    let after = if is_colon_in_code { 1 } else if before == 0 { marks(separator + 1) } else { 0 };
    let blank = separator + 1 + after;
    // The blank also ends the word before the next name, which keeps this linear.
    if !is_code && before + after == 0 || !bytes.get(blank).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let start = skip_whitespace(bytes, blank);
    if start < first_unread {
        return None;
    }
    let quote = opening_quote_len(&bytes[start..]);
    if quote > 0 {
        return if quote_opens(&text[start + quote..], false) { other_value(text, key_start, start) } else { None };
    }
    if bytes.get(start) == Some(&b'`') {
        let end = closing_quote(bytes, start + 1, start + 1);
        #[cfg(test)]
        crate::test_cost::charge(end.unwrap_or_else(|| line_end(bytes, start)) - start);
        if end.is_none() {
            // The value of a word in the code span can have taken the closing backtick with it:
            // `` `mytoken=[REDACTED:secret] ``.
            let end = start + text[start..line_end(bytes, start)].find(SECRET_MARKER)?;
            return is_long_enough(&bytes[start..end]).then_some((start, end));
        }
        return end.filter(|end| text[start + 1..end - 1].chars().nth(3).is_some()).map(|end| (start, end));
    }
    let end = parse_assignment_value(text, start).filter(|&end| !is_code_value(text, (key_start, key_end), start, end))?;
    // A name below a heading in backticks (`**password**:`) keeps its place: a marker there
    // would hide it from the next form of a compacted chat.
    let is_only_code = before + after == 0;
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    if is_only_code
        && let Some((b':' | b'=', word)) = bytes[start..end].split_last()
        && word.iter().all(|&b| is_ident_char(b) || matches!(b, b'*' | b'`'))
        && has_secret_keyword(word)
    {
        return None;
    }
    // A number can be behind a marker for code.
    let has_digit = bytes[start..end].iter().any(u8::is_ascii_digit) || text[start..end].contains(CODE_MARKER);
    let after = end + bytes[end..].iter().take_while(|&&b| b == b' ').count();
    #[cfg(test)]
    crate::test_cost::charge(after - start);
    let is_alone = after == bytes.len() || bytes[after] == b'\r' || is_line_break(bytes, after);
    if has_digit || is_alone { Some((start, end)) } else { joined_secret_end(text, start).map(|end| (start, end)) }
}

const SECRET_KEYWORDS: [&[u8]; 11] = [
    b"password", b"passwd", b"passphrase", b"secret", b"token", b"apikey", b"api_key", b"api-key", b"accesskey", b"access_key", b"access-key",
];

fn has_secret_keyword(ident: &[u8]) -> bool {
    let mut lower = [0u8; 128];
    let len = ident.len().min(lower.len());
    for (dst, &src) in lower[..len].iter_mut().zip(&ident[..len]) {
        *dst = src.to_ascii_lowercase();
    }
    let s = &lower[..len];
    for kw in SECRET_KEYWORDS {
        if find_literal_cs(s, kw).is_some() {
            return true;
        }
    }
    false
}

/// Whether `text[start..end]`, all that would be replaced after the unquoted `name`, is
/// ordinary code and no secret. Its form alone never decides, since a PIN is a number too:
/// a number is kept after the name of an amount (`token_count`), a boolean after that of a
/// yes or no (`has_token`), the bare name of a type after both, and a position after a
/// source file. Other types need no such name, but punctuation that shows they are one.
fn is_code_value(text: &str, name: NameSpan, start: usize, end: usize) -> bool {
    const MAX_LEN: usize = 256;
    // An AWS secret in front of the name goes with its value.
    if start < name.1 || end - start > MAX_LEN {
        return false;
    }
    let (separator, code) = (&text.as_bytes()[name.1..start], &text[start..end]);
    let name = &text.as_bytes()[name.0..name.1];
    let value = code.trim_end_matches([',', ';', ')', ']', '}']);
    // Not the `|` or `>` of a YAML block.
    let is_typed = separator.trim_ascii() == b":";
    is_number(value) && names_an_amount(name)
        || matches!(value, "true" | "false") && names_a_condition(name)
        || separator == b":" && names_a_source_file(name) && is_line_and_column(code)
        || is_typed && is_type_name(value) && (names_an_amount(name) || names_a_condition(name))
        || is_typed && (is_type(code) || is_static_type(code))
}

/// Whether `value` is a decimal number no longer than a time in milliseconds.
fn is_number(value: &str) -> bool {
    const MAX_DIGITS: usize = 13;
    value.starts_with(|c: char| c.is_ascii_digit())
        && value.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'_' | b'.'))
        && value.bytes().filter(|&b| b == b'.').count() <= 1
        && value.bytes().filter(u8::is_ascii_digit).count() <= MAX_DIGITS
}

/// `name` without its last word, and that word: `token`, `count` of `token_count`, and
/// the same of `tokenCount`.
fn split_last_word(name: &[u8]) -> (&[u8], &[u8]) {
    let is_separator = |b: u8| matches!(b, b'_' | b'-' | b'.');
    let start = (1..name.len())
        .rev()
        .find(|&at| is_separator(name[at - 1]) || name[at].is_ascii_uppercase() && !name[at - 1].is_ascii_uppercase())
        .unwrap_or(0);
    let rest = &name[..start];
    let without_separator = rest.split_last().filter(|&(&b, _)| is_separator(b)).map_or(rest, |(_, before)| before);
    (without_separator, &name[start..])
}

fn is_one_of(word: &[u8], words: &[&str]) -> bool {
    words.iter().any(|w| word.eq_ignore_ascii_case(w.as_bytes()))
}

/// Whether `name` is that of an amount, a size or a time: `token_count`, `maxTokens`.
fn names_an_amount(name: &[u8]) -> bool {
    const AMOUNTS: [&str; 24] = [
        "count", "counts", "limit", "size", "length", "len", "index", "idx", "offset", "position", "total", "budget", "usage",
        "ttl", "timeout", "lifetime", "duration", "age", "expiry", "expiration", "seconds", "secs", "ms", "bytes",
    ];
    const BEFORE_TOKENS: [&str; 10] =
        ["max", "min", "num", "total", "used", "input", "output", "prompt", "completion", "cached"];
    let (rest, last) = split_last_word(name);
    let before = split_last_word(rest).1;
    is_one_of(last, &AMOUNTS)
        || is_one_of(last, &["tokens"]) && is_one_of(before, &BEFORE_TOKENS)
        || is_one_of(last, &["in", "at"]) && is_one_of(before, &["expires"])
}

/// Whether `name` is that of a yes or no: `has_token`, `automountServiceAccountToken`,
/// `password_required`.
fn names_a_condition(name: &[u8]) -> bool {
    const FIRST: [&str; 17] = [
        "is", "has", "use", "uses", "enable", "disable", "require", "requires", "allow", "allows", "show", "hide", "should", "can",
        "needs", "skip", "automount",
    ];
    const LAST: [&str; 6] = ["enabled", "disabled", "required", "valid", "expired", "allowed"];
    let field = name.rsplit(|&b| b == b'.').next().unwrap_or(name);
    let first_end = (1..field.len())
        .find(|&at| matches!(field[at], b'_' | b'-') || field[at].is_ascii_uppercase() && !field[at - 1].is_ascii_uppercase())
        .unwrap_or(field.len());
    is_one_of(&field[..first_end], &FIRST) || is_one_of(split_last_word(field).1, &LAST)
}

fn names_a_source_file(name: &[u8]) -> bool {
    const EXTENSIONS: [&str; 27] = [
        "rs", "go", "py", "js", "jsx", "mjs", "cjs", "ts", "tsx", "c", "h", "cc", "cpp", "hpp", "m", "mm", "java", "kt", "swift",
        "rb", "php", "cs", "scala", "zig", "lua", "dart", "vue",
    ];
    let mut parts = name.rsplitn(2, |&b| b == b'.');
    parts.next().is_some_and(|extension| is_one_of(extension, &EXTENSIONS)) && parts.next().is_some_and(|stem| !stem.is_empty())
}

/// Whether `word` is `12:5`, or `125` before the `:` or `)` of a compiler or stack trace.
fn is_line_and_column(word: &str) -> bool {
    let position = word.trim_end_matches([':', ')', ',', ';', '.']);
    let parts = position.split(':').count();
    position.split(':').all(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        && is_position(position)
        && (parts == 2 || parts == 1 && word[position.len()..].starts_with([':', ')']))
}

fn is_type_name(word: &str) -> bool {
    const TYPES: [&str; 48] = [
        "String", "str", "string", "char", "bool", "boolean", "Boolean", "number", "int", "Int", "Integer", "float", "Float", "double",
        "byte", "bytes", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64",
        "Option", "Vec", "Box", "Arc", "Rc", "Cow", "HashMap", "HashSet", "Optional", "List", "list", "Dict", "dict", "Set", "Map",
        "Array", "Promise", "Sequence",
    ];
    TYPES.contains(&word)
}

/// Whether `word` is the start or all of a type: `Option<String>`, `[u8;`, `&str`. The
/// name of a type alone could be a value: only `string;` or `str)` shows that it is code.
fn is_type(word: &str) -> bool {
    let mut names = word.split(|c| !is_word_char(c)).filter(|name| !name.is_empty()).peekable();
    names.peek().is_some()
        && names.all(is_type_name)
        && word.bytes().all(|b| is_word_byte(b) || matches!(b, b'<' | b'>' | b'[' | b']' | b'&' | b'?' | b'|' | b',' | b';' | b')'))
        && (word.contains(['<', '[', '&']) || word.ends_with([',', ';', ')']))
}

/// Whether `code` is `&'static`, `Option<&'static>,`, or goes on up to a later lifetime on the
/// line, whose `'` looks like the end of a string: `&'static str, name: &'static`. All that
/// is between them must read as code too, with no word that is not a type or, between
/// two lifetimes and after a comma, the name of a parameter.
fn is_static_type(code: &str) -> bool {
    const LIFETIME: &str = "&'static";
    let mut parts = code.split(LIFETIME);
    let before = parts.next().unwrap_or_default();
    let mut lifetimes_left = parts.clone().count();
    (before.is_empty() || is_type(before))
        && parts.all(|part| {
            lifetimes_left -= 1;
            let mut rest = part;
            let is_code = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | ',' | ':' | '&' | '<' | '>' | '(' | ')' | '[' | ']' | ';');
            while let Some(at) = rest.find(is_word_char) {
                let word_len = rest[at..].find(|c| !is_word_char(c)).unwrap_or(rest.len() - at);
                let (word, after) = rest[at..].split_at(word_len);
                let is_parameter = lifetimes_left > 0 && part[..part.len() - rest.len() + at].ends_with(", ");
                let is_name = is_parameter && after.starts_with(':') && !word.contains(|c: char| c.is_ascii_digit());
                if !(is_type_name(word) || is_name) {
                    return false;
                }
                rest = after;
            }
            !part.starts_with(is_word_char) && part.chars().all(is_code)
        })
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Where the value assigned to the unquoted name ending at `key_end` starts.
fn assigned_value_start(bytes: &[u8], key_end: usize) -> Option<usize> {
    let sep = skip_whitespace(bytes, key_end);
    matches!(bytes.get(sep), Some(b'=' | b':')).then(|| skip_whitespace(bytes, sep + 1))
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

/// Where the value of the unquoted name at `key_start..key_end` starts, and whether
/// a bare value there is more often code: `token := next()`, `token => token.id`.
/// Unlike `assigned_value_start` this knows separators of two characters, and names
/// that no separator follows.
fn value_start(bytes: &[u8], key_start: usize, key_end: usize) -> Option<(usize, bool)> {
    if bytes[..key_start].ends_with(b"configure set ") {
        return Some((skip_whitespace(bytes, key_end), false));
    }
    if let Some(start) = aws_prompt_value_start(bytes, key_start) {
        return Some((start, false));
    }
    // An arm of a Rust `match`: `Self::Token => "token"`.
    if bytes[..key_start].ends_with(b"::") && bytes[skip_whitespace(bytes, key_end)..].starts_with(b"=>") {
        return None;
    }
    separated_value_start(bytes, key_end)
}

/// Where the value after a separator at `key_end` starts, and whether that separator
/// is `:=` or `=>`.
fn separated_value_start(bytes: &[u8], key_end: usize) -> Option<(usize, bool)> {
    let sep = skip_whitespace(bytes, key_end);
    if bytes[sep..].starts_with(b"=>") || bytes[sep..].starts_with(b":=") {
        return Some((skip_whitespace(bytes, sep + 2), true));
    }
    assigned_value_start(bytes, key_end).map(|start| (start, false))
}

/// Start of the answer to `AWS Secret Access Key [None]: ` of `aws configure`, when
/// the name at `key_start` is the second word of that prompt.
fn aws_prompt_value_start(bytes: &[u8], key_start: usize) -> Option<usize> {
    const PROMPT: &[u8] = b"Secret Access Key [";
    // `****************` and the last four characters of the current key.
    const MAX_CURRENT: usize = 20;
    let current = bytes[key_start..].strip_prefix(PROMPT)?;
    let len = current.iter().take(MAX_CURRENT + 1).position(|&b| b == b']')?;
    let start = key_start + PROMPT.len() + len + b"]: ".len();
    current[len..].starts_with(b"]: ").then_some(start)
}

fn skip_whitespace(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// Whether a line ends at `at`, for every reading that the regex of rule 5 does not
/// know. A chat is compacted in its encoded form, where the commands of a tool call
/// are separated by `\n`, `\u000a` or, encoded twice, `\\n`. A tab counts too. As this
/// can also be a real backslash, the readings of the regex do not stop here.
fn is_line_break(bytes: &[u8], at: usize) -> bool {
    line_break_len(bytes, at).is_some()
}

fn line_break_len(bytes: &[u8], at: usize) -> Option<usize> {
    const CODES: [&[u8]; 6] = [b"n", b"r", b"t", b"u000a", b"u000d", b"u0009"];
    match bytes.get(at)? {
        b'\n' => Some(1),
        // Only at the first backslash, so that a long run of them is read once.
        b'\\' if at == 0 || bytes[at - 1] != b'\\' => {
            let run = bytes[at..].iter().take_while(|&&b| b == b'\\').count();
            CODES.iter().find(|code| bytes[at + run..].starts_with(code)).map(|code| run + code.len())
        }
        _ => None,
    }
}

/// Whether `bytes[start..end]`, the value of `name`, is only the start of a YAML block or of
/// a list, or nothing, before encoded line breaks: `|\\n`, `[\\n`, `\\u000a`. In the encoded
/// form of a chat the real value stands on the lines below. A marker here would hide from
/// the decoded text, which is redacted next, that there is one. The backslashes of a quote
/// can follow.
fn opens_lines_below(bytes: &[u8], name: NameSpan, replaced_end: usize, start: usize, end: usize) -> bool {
    // Of a line break in the arguments of a tool call. One with fewer or more backslashes was
    // typed, and stays as it is in the decoded text.
    const DEPTH: usize = 2;
    let value = &bytes[start..end];
    let opener_len = match value {
        [b'[', ..] => 1,
        [b'|' | b'>', options @ ..] => {
            1 + options.iter().take_while(|b| matches!(b, b'+' | b'-') || b.is_ascii_digit()).count()
        }
        _ => 0,
    };
    let is_typed = |at: usize| bytes[at..].iter().take_while(|&&b| b == b'\\').count() != DEPTH;
    let Some(first_break) = new_line_len(value, opener_len) else { return false };
    let mut at = opener_len + first_break;
    while let Some(len) = line_break_len(value, at) {
        at += len;
    }
    #[cfg(test)]
    crate::test_cost::charge(at);
    // Up to a line break that was not typed.
    let line_below = || {
        let is_end = |&at: &usize| bytes[at] == b'\n' || new_line_len(bytes, at).is_some() && !is_typed(at);
        &bytes[end..(end..bytes.len()).find(is_end).unwrap_or(bytes.len())]
    };
    !is_typed(start + opener_len)
        && value[at..].iter().all(|&b| b == b'\\')
        && (opener_len > 0 || !names_a_value(line_below()))
        && is_first_value(bytes, name, replaced_end)
}

/// Whether the name at `key_start..key_end` cannot be in the value of another one, which
/// ends with the line in the decoded text and would leave the lines below:
/// `TOKEN="password: |\\n`. No secret name with a value stands before it on its line, and
/// no replacement, which ends at `replaced_end`, has joined that line to the one above.
fn is_first_value(bytes: &[u8], (key_start, key_end): NameSpan, replaced_end: usize) -> bool {
    // The last letter of the line break can be read as the first one of the name.
    let line_start = |at: usize| new_line_len(bytes, at).map(|len| at + len).filter(|&end| end <= key_end);
    let start = (0..key_start).rev().find_map(line_start).unwrap_or(0);
    (start == 0 || replaced_end < start) && !names_a_value(&bytes[start.min(key_start)..key_start])
}

/// [`line_break_len`] without tabs.
fn new_line_len(bytes: &[u8], at: usize) -> Option<usize> {
    line_break_len(bytes, at).filter(|len| !matches!(bytes[at + len - 1], b't' | b'9'))
}

/// Whether a secret name with a value stands on `line`. A name above it would take that name
/// for its value, and the value of it would be left.
fn names_a_value(line: &[u8]) -> bool {
    #[cfg(test)]
    crate::test_cost::charge(line.len());
    let mut at = 0;
    while at < line.len() {
        let len = line[at..].iter().take_while(|&&b| is_ident_char(b)).count();
        let word = &line[at..at + len];
        let is_name = has_secret_keyword(word) || word.eq_ignore_ascii_case(b"key");
        at += len.max(1);
        // Quotes, a bracket and the marks of Markdown can stand before the separator.
        let after = || line[at..].iter().find(|b| !matches!(b, b' ' | b'"' | b'\'' | b'\\' | b']' | b'*' | b'`'));
        if is_name && matches!(after(), Some(b':' | b'=' | b',')) {
            return true;
        }
    }
    false
}

fn line_end(bytes: &[u8], start: usize) -> usize {
    let end = (start..bytes.len()).find(|&at| is_line_break(bytes, at)).unwrap_or(bytes.len());
    if end > start && bytes[end - 1] == b'\r' { end - 1 } else { end }
}

/// The value at `start` in the forms that the regex of rule 5 does not know: a YAML
/// block, a list of strings, a quote that is never closed, and a bare value that
/// goes on after a blank or a quote. The third number is the end of the part in which
/// no name is looked for any more.
fn long_value(text: &str, key_start: usize, start: usize, is_loose: bool) -> Option<(usize, usize, usize)> {
    let bytes = text.as_bytes();
    if let Some((first, end)) = yaml_block(bytes, key_start, start) {
        return Some((first, end, end));
    }
    if let Some((first, end)) = string_list(text, start) {
        // After quotes with several backslashes a bare value can go on.
        return Some(bare_value_end(text, start).map_or((first, end, end), |(bare_end, read_end)| {
            (start, end.max(bare_end), read_end)
        }));
    }
    let end = match opening_quote_len(&bytes[start..]) {
        0 if is_loose => match joined_secret_end(text, start) {
            // A name in it can have a longer value, so names are still looked for there.
            Some(end) => return Some((start, end, start)),
            None => generated_value_end(text, start)?,
        },
        0 => return bare_value_end(text, start).map(|(end, read_end)| (start, end, read_end)),
        quote => quoted_string_end(text, start, quote == 2)?,
    };
    Some((start, end, end))
}

/// The lines after `name: |` that are indented more than the name, which is the first
/// on its line as in YAML, after `- ` at most.
fn yaml_block(bytes: &[u8], key_start: usize, start: usize) -> Option<(usize, usize)> {
    if !matches!(bytes.get(start), Some(b'|' | b'>')) {
        return None;
    }
    let is_option = |b: &u8| matches!(b, b'+' | b'-' | b' ') || b.is_ascii_digit();
    let indicator_end = start + 1 + bytes[start + 1..].iter().take_while(|b| is_option(b)).count();
    let indent = |line: &[u8]| line.iter().take_while(|&&b| b == b' ').count();
    let key_start = key_start - usize::from(matches!(bytes[..key_start], [.., b'"' | b'\'']));
    let key_indent = bytes[..key_start].iter().rev().take_while(|b| matches!(b, b' ' | b'-')).count();
    if !matches!(bytes[..key_start - key_indent], [] | [.., b'\n']) {
        return None;
    }
    let has_comment = bytes[..indicator_end].ends_with(b" ") && bytes[indicator_end..].starts_with(b"#");
    let indicator_end = if has_comment { line_end(bytes, indicator_end) } else { indicator_end };
    if !matches!(bytes[indicator_end..], [b'\n', ..] | [b'\r', b'\n', ..]) {
        return None;
    }

    let first = skip_whitespace(bytes, indicator_end);
    let mut block_end = None;
    let mut pos = indicator_end;
    while let Some(len) = bytes[pos..].iter().position(|&b| b == b'\n') {
        let line = pos + len + 1;
        let end = line_end(bytes, line);
        if !bytes[line..end].iter().all(u8::is_ascii_whitespace) {
            if indent(&bytes[line..end]) <= key_indent {
                break;
            }
            block_end = Some(end);
        }
        pos = end;
    }
    block_end.map(|end| (first, end))
}

/// End of the string in triple quotes at `start`, which can span lines, or of its line
/// if it is never closed.
fn triple_quoted_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let quotes = bytes.get(start..start + 3).filter(|_| is_triple_quote(bytes, start))?;
    let body = start + quotes.len();
    // In `"""Get the token:"""` they close a docstring.
    let is_after_colon = matches!(bytes[..start].trim_ascii_end(), [.., before, b':'] if !matches!(before, b'"' | b'\''));
    if is_after_colon && bytes.get(body).is_none_or(u8::is_ascii_whitespace) {
        return None;
    }
    let mut end = body;
    let close = loop {
        let Some(off) = find_literal_cs(&bytes[end..], quotes) else { break None };
        end += off;
        if bytes[end - 1] != b'\\' {
            break Some(end);
        }
        end += 1;
    };
    // The next search starts behind the quotes found here, which keeps this linear.
    #[cfg(test)]
    crate::test_cost::charge(close.unwrap_or(bytes.len()) - start);
    let (body_end, end) = close.map_or_else(|| (line_end(bytes, body), line_end(bytes, body)), |at| (at, at + quotes.len()));
    text[body..body_end].chars().nth(3).map(|_| end)
}

fn is_triple_quote(bytes: &[u8], start: usize) -> bool {
    bytes[start..].starts_with(br#"""""#) || bytes[start..].starts_with(b"'''")
}

/// The strings of the list at `start`, without its brackets. One of them must be
/// long enough for a value.
fn string_list(text: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let first = skip_whitespace(bytes, start + 1);
    let mut end = first;
    let mut has_value = false;
    let mut pos = first;
    loop {
        // A chat that is compacted has more than one backslash before a quote.
        let backslashes = bytes[pos..].iter().take_while(|&&b| b == b'\\').count();
        let quote = backslashes + 1;
        if !matches!(bytes.get(pos + backslashes), Some(b'"' | b'\'')) {
            break;
        }
        let value_end = if backslashes < 2 {
            quoted_value_end(text, pos, backslashes == 1)
        } else {
            closing_quote(bytes, pos + quote, pos + quote).filter(|end| end - pos >= 2 * quote + 4)
        };
        has_value |= value_end.is_some();
        // A short string has its end within four characters.
        let Some(string_end) = value_end.or_else(|| closing_quote(bytes, pos + quote, pos + quote)) else {
            break;
        };
        end = string_end;
        pos = skip_whitespace(bytes, end);
        if bytes.get(pos) != Some(&b',') {
            break;
        }
        pos = skip_whitespace(bytes, pos + 1);
    }
    has_value.then_some((first, end))
}

/// End of the quoted value at `start`, or of its line if the quote is never closed.
fn quoted_string_end(text: &str, start: usize, escaped: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let body = start + 1 + usize::from(escaped);
    let end = quoted_value_end(text, start, escaped);
    if bytes[body..].starts_with(b"$(") {
        // The quotes inside `"$(echo "...")"` do not end the value.
        let after = substitution_end(bytes, body);
        return end.max(Some(closing_quote(bytes, body, after).unwrap_or_else(|| line_end(bytes, after))));
    }
    if end.is_some() || closing_quote(bytes, body, body).is_some() {
        return end;
    }
    // Without a closing quote, this one can still close a string that starts before
    // the name: `"Enter token: "`. Then the line has an odd number of them so far.
    let line_start = (0..start).rev().find(|&at| is_line_break(bytes, at)).unwrap_or(0);
    let is_same = |at: &usize| bytes[*at] == bytes[body - 1] && (*at > 0 && bytes[at - 1] == b'\\') == escaped;
    let opens = (line_start..start).filter(is_same).count() % 2 == 0 || quote_opens(&text[body..], true);
    let end = line_end(bytes, body);
    (opens && text[body..end].chars().count() >= 4).then_some(end)
}

/// End of the first quote on the line from `from` on that can close the one before
/// `body`. An escaped quote does not close a plain one.
fn closing_quote(bytes: &[u8], body: usize, from: usize) -> Option<usize> {
    let quote = bytes[body - 1];
    let escaped = bytes[..body - 1].ends_with(b"\\");
    let closes = |at: usize| bytes[at] == quote && (escaped || bytes[at - 1] != b'\\');
    let at = (from..bytes.len()).find(|&at| is_line_break(bytes, at) || closes(at))?;
    (bytes[at] == quote).then_some(at + 1)
}

/// Whether the quote before `rest` starts a string, going by what follows it. With
/// `in_code`, an operator can follow the end of a string too: `"token=" + token`.
fn quote_opens(rest: &str, in_code: bool) -> bool {
    rest.chars().next().is_some_and(|c| {
        !(c.is_whitespace()
            || in_code && is_line_break(rest.as_bytes(), 0)
            || matches!(c, ',' | ';' | ':' | ')' | ']' | '}')
            || in_code && matches!(c, '+' | '|' | '&' | '<' | '>' | '.' | '/' | '"' | '\''))
    })
}

/// End of a bare value read like a word of a shell: `\ ` and `$(...)` belong to it,
/// and so does a string that starts inside it (`abcd"..."`, `{db:"..."`).
///
/// The second number is the end of its first word, blanks in a string not included: a
/// name after that can have a longer value.
fn bare_value_end(text: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut pos = start;
    // End of a string with more text joined to it, and the first blank inside it. After
    // that blank only the string and the rest of its last word are added, so that a long
    // chain of strings is not read again for every name in it.
    let mut string_end = start;
    let mut word_end = None;
    while pos < bytes.len() {
        let quote = opening_quote_len(&bytes[pos..]);
        let is_end = bytes[pos].is_ascii_whitespace() || is_line_break(bytes, pos);
        if pos >= string_end && (is_end || word_end.is_some() && quote > 0) {
            break;
        }
        if is_end {
            word_end = word_end.or(Some(pos));
        }
        if word_end.is_some() {
            pos += text[pos..].chars().next().map_or(1, char::len_utf8);
        } else if quote > 0 {
            if !continues_with_string(text, start, pos, quote) {
                if pos < string_end {
                    pos += quote;
                    continue;
                }
                break;
            }
            // Only the next quote is tried, which keeps this linear.
            match closing_quote(bytes, pos + quote, pos + quote) {
                Some(end) if bytes.get(end).is_some_and(u8::is_ascii_alphanumeric) => {
                    // The apostrophes of `user's key doesn't` are no quotes.
                    let is_apostrophe =
                        ["'s ", "'t ", "'d ", "'m ", "'re ", "'ll ", "'ve "].iter().any(|s| text[pos..].starts_with(s));
                    if !is_apostrophe && pos >= string_end {
                        string_end = end;
                    }
                    pos += quote;
                }
                Some(end) if end < string_end || quote_opens(&text[end..], true) => pos = end,
                Some(end) => {
                    pos = end;
                    break;
                }
                None => pos += quote,
            }
        } else if bytes[pos..].starts_with(b"$(") {
            pos = substitution_end(bytes, pos);
        } else if bytes[pos..].starts_with(br"\ ") {
            pos += 2;
        } else {
            pos += text[pos..].chars().next().map_or(1, char::len_utf8);
        }
    }
    text[start..pos].chars().nth(3).map(|_| (pos, word_end.unwrap_or(pos)))
}

/// Whether the quote at `at` starts a string that belongs to the bare value from
/// `start`. It does not when it closes a string around the value, or after a bracket
/// or a comma, where another item starts: `getenv("..."`, `{"..."`. A quote that is
/// escaped more than once is left for `compact`, which looks at the decoded text too.
fn continues_with_string(text: &str, start: usize, at: usize, quote: usize) -> bool {
    let head = &text.as_bytes()[start..at];
    if !quote_opens(&text[at + quote..], true)
        || matches!(head.last(), Some(b'(' | b'[' | b'{' | b','))
        || head.ends_with(SECRET_MARKER.as_bytes())
        || ends_with_code_marker(head)
        || !head.is_empty() && head.iter().all(|&b| b == b'\\')
    {
        return false;
    }
    // A name inside the value has this string for its own: `{password:"..."`.
    let Some((b':' | b'=', name)) = head.split_last() else {
        return true;
    };
    let name_start = name.iter().rposition(|&b| !is_ident_char(b)).map_or(0, |at| at + 1);
    !has_secret_keyword(&name[name_start..])
}

fn ends_with_code_marker(head: &[u8]) -> bool {
    head.strip_suffix(b"]").is_some_and(|head| {
        let letters = head.iter().rev().take_while(|b| b.is_ascii_lowercase()).count();
        head[..head.len() - letters].ends_with(CODE_MARKER.as_bytes())
    })
}

/// End of the `$(...)` at `start`, or of its line if it is never closed.
fn substitution_end(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0usize;
    for (at, &b) in bytes.iter().enumerate().skip(start + 1) {
        match b {
            _ if is_line_break(bytes, at) => break,
            b'(' => depth += 1,
            b')' if depth == 1 => return at + 1,
            b')' => depth -= 1,
            _ => {}
        }
    }
    line_end(bytes, start)
}

/// End of the bare value at `start` if it looks generated: at least eight characters
/// with a letter and a digit, and no bracket or `$` as in code.
fn generated_value_end(text: &str, start: usize) -> Option<usize> {
    const MIN_LEN: usize = 8;
    let end = parse_assignment_value(text, start)?;
    #[cfg(test)]
    crate::test_cost::charge(end - start);
    let end = (start..end).find(|&at| is_line_break(text.as_bytes(), at)).unwrap_or(end);
    let value = text[start..end].trim_end_matches(['\\', ',', ';', ')', ']', '}']);
    (value.len() >= MIN_LEN
        && value.bytes().any(|b| b.is_ascii_alphabetic())
        && value.bytes().any(|b| b.is_ascii_digit())
        && !value.contains(['(', '[', '{', '$']))
    .then_some(start + value.len())
}

/// Length of the quote, plain or escaped, that `value` opens with; 0 if none.
fn opening_quote_len(value: &[u8]) -> usize {
    match value {
        [b'\\', b'"' | b'\'', ..] => 2,
        [b'"' | b'\'', ..] => 1,
        _ => 0,
    }
}

/// Where the value assigned to the name at `key_start..key_end` starts when that name
/// is itself quoted. A quoted value must be escaped like the name. The marker of rule
/// 4 can be the end of a name: `"Bearer token"`.
fn quoted_name_value_start(bytes: &[u8], key_start: usize, key_end: usize, is_marker: bool) -> Option<usize> {
    const QUOTES: [&[u8]; 4] = [b"\"", b"'", b"\\\"", b"\\'"];
    let quote = QUOTES
        .into_iter()
        .find(|q| (is_marker || bytes[..key_start].ends_with(q)) && bytes[key_end..].starts_with(q))?;
    let (start, _) = separated_value_start(bytes, key_end + quote.len())?;
    let value_quote = opening_quote_len(&bytes[start..]);
    (start < bytes.len() && (value_quote == 0 || value_quote == quote.len())).then_some(start)
}

/// Where the value starts that an index or a call assigns to the quoted name at
/// `key_start..key_end`. A quoted value must be escaped like the name.
fn set_name_value_start(bytes: &[u8], key_start: usize, key_end: usize) -> Option<usize> {
    let quote = opening_quote_len(&bytes[key_end..]);
    let before = bytes[..key_start].strip_suffix(&bytes[key_end..key_end + quote]).filter(|_| quote > 0)?;
    let name_end = key_end + quote;
    let start = match bytes.get(name_end)? {
        b']' => separated_value_start(bytes, name_end + 1)?.0,
        b',' if is_setter_argument(before) => skip_whitespace(bytes, name_end + 1),
        _ => return None,
    };
    let value_quote = opening_quote_len(&bytes[start..]);
    (value_quote == 0 || value_quote == quote).then_some(start)
}

/// The string in triple quotes after the name at `key_start..key_end`, quoted or not.
fn triple_quoted_value(text: &str, key_start: usize, key_end: usize, first_unread: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let start = quoted_name_value_start(bytes, key_start, key_end, false)
        .or_else(|| separated_value_start(bytes, key_end).map(|(start, _)| start))
        .filter(|&start| start >= first_unread)?;
    triple_quoted_end(text, start).map(|end| (start, end))
}

/// Whether the text `before` a name ends in a call that sets it: `define( `,
/// `os.Setenv(`. In other calls the next argument is often no secret, as in
/// `get("token", "none")`.
fn is_setter_argument(before: &[u8]) -> bool {
    let call = before.trim_ascii_end();
    #[cfg(test)]
    crate::test_cost::charge(before.len() - call.len() + 1);
    [b"define(".as_slice(), b"setenv(", b"putenv("].iter().any(|name| {
        call.len().checked_sub(name.len()).is_some_and(|at| {
            at_word_start(call, at) && call[at..].eq_ignore_ascii_case(name)
        })
    })
}

/// What replaces `value`. A private key in it stays visible as one, since a compaction
/// looks for the rest of that key in later messages.
fn value_marker(value: &str) -> &'static str {
    if value.contains(KEY_MARKER) { KEY_MARKER } else { SECRET_MARKER }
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
        #[cfg(test)]
        crate::test_cost::charge(end - start);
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
            r#""token":"#,
            r#""token": "\"#,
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
            // The rest of a bare value, after an escaped space or an escaped quote.
            (r#"password=abc\ token="FAKE_VALUE_0123""#, "password=[REDACTED:secret][REDACTED:secret]", 2),
            (r#"secret=C:\dir\"FAKE_VALUE_0123""#, "secret=[REDACTED:secret]", 1),
            // Here `\t` reads as an encoded tab, so the value ends where the regex has it.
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
            // Only a quote that closes a string is no start of the second half.
            ("curl -u KEY:'!fake value' x", "curl -u KEY:[REDACTED:secret] x", 2),
            ("KEY:'_fakevalue1'", "KEY:[REDACTED:secret]", 2),
            (r#"KEY:"$ecret-value""#, "KEY:[REDACTED:secret]", 2),
            // An AWS secret can start like a path.
            ("KEY:SECRET40:FAKE99", "KEY:[REDACTED:secret]", 2),
            ("KEY:SECRET40/us-east-1", "KEY:[REDACTED:secret]", 2),
            // Digits only, but too many for a port.
            ("KEY:123456", "KEY:[REDACTED:secret]", 2),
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
            ("KEYSECRET40", "KEYSECRET40", 1),
            ("KEY 0123456789ABCDEF0123456789ABCDEF01234567", "KEY 0123456789ABCDEF0123456789ABCDEF01234567", 1),
            ("KEY FakeNameFakeNameFakeNameFakeNameFakeName", "KEY FakeNameFakeNameFakeNameFakeNameFakeName", 1),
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
            "KEY:65535",
            "KEY:/Users/bob/Projects/App2/src/components/main",
            r#"f("KEY:") + g("x")"#,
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
    fn every_separator_and_a_list_lead_to_the_value() {
        check(&[
            (r#"token := "FAKE_VALUE_0123""#, "token := [REDACTED:secret]", 1),
            (r#"token:="FAKE VALUE" x"#, "token:=[REDACTED:secret] x", 1),
            ("API_TOKEN := fakevalue0123", "API_TOKEN := [REDACTED:secret]", 1),
            (r#"{ :token => "FAKE_VALUE_0123" }"#, "{ :token => [REDACTED:secret] }", 1),
            ("['password' => 'fake value', 'n' => 1]", "['password' => [REDACTED:secret], 'n' => 1]", 1),
            (r#"tokens = ["FAKE_1", "ab", "FAKE_2"] x"#, "tokens = [[REDACTED:secret]] x", 1),
            (r#"{"tokens": ["ab", "FAKE_2"], "n": 1}"#, r#"{"tokens": [[REDACTED:secret]], "n": 1}"#, 1),
            ("\"tokens\": [\n  \"FAKE_1\",\n  \"FAKE_2\"\n]", "\"tokens\": [\n  [REDACTED:secret]\n]", 1),
            (r#"tokens: [\\\"FAKE_1\\\", \\\"a\\\", \\\"FAKE_2\\\"]"#, "tokens: [REDACTED:secret]]", 1),
            (r#""{\"tokens\": [\"FAKE_1\", \"FAKE_2\"]}""#, r#""{\"tokens\": [[REDACTED:secret]]}""#, 1),
        ]);
    }

    #[test]
    fn a_value_on_the_next_lines_is_covered() {
        check(&[
            ("access_token: |\n  FAKE_1\n\n  FAKE 2\nn: 1", "access_token: |\n  [REDACTED:secret]\nn: 1", 1),
            ("a:\n  token: >-\r\n    fake\r\n  n: 1", "a:\n  token: >-\r\n    [REDACTED:secret]\r\n  n: 1", 1),
            ("- \"token\": |\n    FAKE_1", "- \"token\": |\n    [REDACTED:secret]", 1),
            ("\"api_key\":\n  \"FAKE_VALUE_0123\"", "\"api_key\":\n  [REDACTED:secret]", 1),
            ("token: |2+ \n  FAKE_1", "token: |2+ \n  [REDACTED:secret]", 1),
            ("password: | # note\n  FAKE_1\nn: 1", "password: | # note\n  [REDACTED:secret]\nn: 1", 1),
            ("password: >- # a note\r\n  FAKE_1", "password: >- # a note\r\n  [REDACTED:secret]", 1),
            ("\"api_key\":\n  fakevalue0123", "\"api_key\":\n  [REDACTED:secret]", 1),
            // The keys beside the name are not part of the block.
            (
                "- password: |\n    FAKE_1\n  user: bob\n",
                "- password: |\n    [REDACTED:secret]\n  user: bob\n",
                1,
            ),
            ("Unexpected token: >\n    at parse (a.js:1:2)", "Unexpected token: >\n    at parse (a.js:1:2)", 0),
            // Not indented, so not part of the block.
            ("| token: |\n| value |", "| token: |\n| value |", 0),
        ]);
    }

    #[test]
    fn a_name_below_a_heading_keeps_its_own_value_hidden() {
        const HEADINGS: [&str; 4] = ["Secrets:\n\n", "password:\n ", "## API tokens:\n", "tokens =\r\n\r\n"];
        for heading in HEADINGS {
            for entry in [
                "**API_TOKEN**: FAKE1234",
                "**API_TOKEN:** `FAKE 1234`",
                "- **API_TOKEN**: FAKE1234\n- **DB_TOKEN**: FAKEabcd",
                "* API_TOKEN: FAKE1234\n* DB_TOKEN: FAKEabcd",
                "1. token: FAKE1234\n2. token: FAKEabcd",
                "**API_TOKEN**: FAKE1234\n**DB_TOKEN**: FAKEabcd",
                "setenv(\"token\", FAKE12345)",
                "define( 'token', 'FAKE 1234')",
                "token : str = FAKE12345",
                "token: str = FAKE12345",
                "TOKEN: &'static str = \"FAKE 1234\"",
                "access key: FAKE12345",
                "**access key:** \"FAKE 1234\"",
                "token: \"\"\"a\nFAKE1234\"\"\"",
                "```\nAPI_TOKEN=FAKE1234\n```",
                "```bash\nexport API_TOKEN=FAKE1234\nexport DB_TOKEN=FAKEabcd\n```",
                "Passwords:\n FAKE1234",
                "Passwords:\n\n**API_TOKEN**: FAKE1234",
                // No name, or one that cannot be told from a password.
                "FAKEhorse",
                "  FAKE1234 token=FAKEabcd",
                "my_token:FAKE1234",
            ] {
                let text = format!("{heading}{entry}\nend");
                let out = clean(&text).0;
                assert!(!out.contains("FAKE") && out.ends_with("end"), "{text}\n-> {out}");
                check_second_pass(&text);
            }
        }
        check(&[
            ("Secrets:\n\n**API_TOKEN**: FAKE1234", "Secrets:\n\n[REDACTED:secret] [REDACTED:secret]", 2),
            ("Secrets:\n\n**token_count**: 12345", "Secrets:\n\n[REDACTED:secret] 12345", 1),
            ("Secrets:\n\nAPI_TOKEN_FILE is read first", "Secrets:\n\n[REDACTED:secret] is read first", 1),
        ]);
    }

    #[test]
    fn a_value_in_a_yaml_map_below_a_secret_name_is_covered() {
        check(&[
            ("secrets:\n  db: FAKE1234", "secrets:\n  db: [REDACTED:secret]", 1),
            (
                "secrets:\n  db: FAKE1234\n  database: FAKE5678\nend: here",
                "secrets:\n  db: [REDACTED:secret]\n  database: [REDACTED:secret]\nend: here",
                2,
            ),
            // Rule 5 takes the name of the first member. One word or a string behind it is its value.
            ("secrets:\n  database: FAKE one two", "secrets:\n  [REDACTED:secret] [REDACTED:secret]", 2),
            ("secrets:\n  database: FAKE5678", "secrets:\n  [REDACTED:secret] [REDACTED:secret]", 2),
            ("secrets:\n  database: 'FAKE 5678'", "secrets:\n  [REDACTED:secret] '[REDACTED:secret]'", 2),
            // It also takes the second of two headings.
            ("tokens:\nsecrets:\n  db: FAKE1234", "tokens:\n[REDACTED:secret]\n  db: [REDACTED:secret]", 2),
            // Nested maps, blank lines and comments, which can stand at any indent.
            (
                "a:\n  tokens:\n    db:\n      user: FAKE1234\n\n# note\n    ci: FAKE5678\n  other: value",
                "a:\n  tokens:\n    db:\n      user: [REDACTED:secret]\n\n# note\n    ci: [REDACTED:secret]\n  other: value",
                2,
            ),
            // Quotes stay, and comments.
            (
                "\"api-keys\": # note\n  \"d b\": \"FAKE #12\" # one\n  'ci': 'FAKE' # two\n  web: FAKE#12 # three",
                "\"api-keys\": # note\n  \"d b\": \"[REDACTED:secret]\" # one\n  'ci': '[REDACTED:secret]' # two\n  web: [REDACTED:secret] # three",
                3,
            ),
            ("secrets:\n  db: &main FAKE1234", "secrets:\n  db: &main [REDACTED:secret]", 1),
            ("secrets:\n  db: FAKE horse é", "secrets:\n  db: [REDACTED:secret]", 1),
            // `key` can name a secret or be one.
            (
                "apiKeys:\n  - name: prod\n    key: FAKE4f9a8b7c6d5e\n  - key: 'FAKE5678'",
                "apiKeys:\n  - name: prod\n    key: [REDACTED:secret]\n  - key: '[REDACTED:secret]'",
                2,
            ),
            // A blank before the colon.
            ("secrets :\n  db : FAKE1234\n  \"ci\" : FAKE5678", "secrets :\n  db : [REDACTED:secret]\n  \"ci\" : [REDACTED:secret]", 2),
            ("secrets:\n  database : FAKE1234", "secrets:\n  [REDACTED:secret] : [REDACTED:secret]", 2),
            // Base64 can start with a `/`.
            ("secrets:\n  db: /FAKEZm9vYmFy123=", "secrets:\n  db: [REDACTED:secret]", 1),
            // CRLF and tabs.
            ("secrets:\r\n  db: FAKE1234\r\nend: here\r\n", "secrets:\r\n  db: [REDACTED:secret]\r\nend: here\r\n", 1),
            ("secrets:\n\tdb:\tFAKE1234", "secrets:\n\tdb:\t[REDACTED:secret]", 1),
            // A list, at the indent of the heading or deeper.
            (
                "secrets:\n- name: main\n  value: FAKE1234\nend: here",
                "secrets:\n- name: main\n  value: [REDACTED:secret]\nend: here",
                1,
            ),
            (
                "- myApiKeys:\n    db: FAKE1234\n  other: value\n- db: value",
                "- myApiKeys:\n    db: [REDACTED:secret]\n  other: value\n- db: value",
                1,
            ),
            // Two blocks in prompt text.
            (
                "Why does this fail?\npasswords:\n  db: FAKE1234\nand this\nDB_SECRET:\n  ci: FAKE5678\nThanks: a lot",
                "Why does this fail?\npasswords:\n  db: [REDACTED:secret]\nand this\nDB_SECRET:\n  ci: [REDACTED:secret]\nThanks: a lot",
                2,
            ),
        ]);
    }

    /// Rule 5 has replaced the name of the first member. Another line with the same value says
    /// nothing about it.
    #[test]
    fn the_first_member_is_hidden_whatever_stands_before_its_value_elsewhere() {
        for before in [
            "db:\n  password: FAKE1234\n",
            "env:\n  API_TOKEN: FAKE1234\n",
            "a:\n  # password: FAKE1234\n",
            "a:\n  token: abcdFAKE1234\n",
            "a:\n  name: FAKE1234\n",
            "a:\n  name: FAKE1234 # note\n",
            "password_x:\n  name: FAKE1234\n",
            "token:\n  name: FAKE1234\n",
        ] {
            for member in [
                "database: FAKE1234",
                "database : FAKE1234",
                "database: 'FAKE1234'",
                "\"database\": \"FAKE1234\"",
                "\"database\": FAKE1234",
                "'database': 'FAKE1234'",
                "\"my name\" : FAKE1234 # note",
                "data\\ base: FAKE1234",
                "\"data\\ base\" FAKE1234",
                "'database' FAKE1234 # note",
                "\"db\": \"FAKE1234\"",
                "- \"database\": FAKE1234",
                "password: ab FAKE1234",
                "Enter FAKE1234",
                "Enter FAKE1234 # note",
            ] {
                for text in [format!("{before}secrets:\n  {member}\nend"), format!("secrets:\n  {member}\n{before}end")] {
                    let (out, _) = clean(&text);
                    let (start, end) = if text.starts_with("secrets") { (0, out.find(&before[..3]).unwrap()) } else { (out.find("secrets:").unwrap(), out.len()) };
                    assert!(!out[start..end].contains("FAKE"), "{text}\n-> {out}");
                }
            }
        }
        // All names before this value say that it is no secret.
        let text = "a:\n  name: my-db\ntoken:\n  name: my-db\n";
        assert_eq!(clean(text).0, "a:\n  name: my-db\ntoken:\n  [REDACTED:secret] my-db\n");
    }

    #[test]
    fn a_later_member_with_a_quoted_name_is_covered() {
        check(&[
            (
                "secrets:\n  a: 1\n  \"db\": \"FAKE1234\"\n  'database': FAKE5678",
                "secrets:\n  a: 1\n  \"db\": \"[REDACTED:secret]\"\n  'database': [REDACTED:secret]",
                2,
            ),
            // Rule 5 does not judge the members of these names, although they hold a secret word.
            (
                "secrets:\n  a: 1\n  \"vault/password\": FAKE1234\n  ``token``: FAKE5678\n  \"password\": FAKEhorse",
                "secrets:\n  a: 1\n  \"vault/password\": [REDACTED:secret]\n  ``token``: [REDACTED:secret]\n  \"password\": [REDACTED:secret]",
                3,
            ),
            ("secrets:\n  a: 1\n  API key:\n    db: FAKE1234", "secrets:\n  a: 1\n  API key:\n    db: [REDACTED:secret]", 1),
            // Base64 can end in a `=` too.
            (
                "secrets:\n  a: 1\n  API key: a FAKEhorse=\n  db: FAKE1234",
                "secrets:\n  a: 1\n  API key: a FAKEhorse=\n  db: [REDACTED:secret]",
                1,
            ),
            // Rule 5 takes a quoted heading below another one.
            ("tokens:\n\"secrets\": # a\n  db: FAKE1234", "tokens:\n[REDACTED:secret]: # a\n  db: [REDACTED:secret]", 2),
        ]);
    }

    #[test]
    fn a_heading_can_end_in_a_secret_word_in_any_case() {
        for heading in ["APITokens:", "AWSSecrets:", "DBPasswords:", "dbpasswords:", "mysecrets:", "API_KEYS:", "api.key:", "access.keys:", "secret.key:", "AccessKey:", "'secret-key':", "secretkeys:"] {
            let (out, hits) = clean(&format!("{heading}\n  a: 1\n  db: FAKE1234\nend"));
            assert_eq!((out, hits), (format!("{heading}\n  a: 1\n  db: [REDACTED:secret]\nend"), 1));
        }
    }

    #[test]
    fn items_below_a_secret_name_that_look_generated_are_covered() {
        check(&[
            (
                "tokens:\n  - FAKE1234abcd\n  - \"FAKE5678abcd\" # two\nend: here",
                "tokens:\n  - [REDACTED:secret]\n  - \"[REDACTED:secret]\" # two\nend: here",
                2,
            ),
            ("tokens:\n- FAKE1234abcd,\n- FAKE5678abcd)", "tokens:\n- [REDACTED:secret],\n- [REDACTED:secret])", 2),
            ("tokens:\n- FAKE1234abcd\n- FAKEhorse", "tokens:\n- [REDACTED:secret]\n- FAKEhorse", 1),
            ("secrets:\n  - db_password\n  - fake 1234 abcd\n  - ab12", "secrets:\n  - db_password\n  - fake 1234 abcd\n  - ab12", 0),
        ]);
    }

    #[test]
    fn a_list_with_a_comment_before_its_first_string_is_covered() {
        check(&[
            (
                "tokens: [ # list\n  \"FAKE1234\",\n  \"FAKE5678\"\n]\nend",
                "tokens: [ # list\n  \"[REDACTED:secret]\",\n  \"[REDACTED:secret]\"\n]\nend",
                2,
            ),
            (
                "const apiKeys = [ // list\r\n  'FAKE1234', // one\r\n  # two\r\n  'ab', 'FAKE5678'];",
                "const apiKeys = [ // list\r\n  '[REDACTED:secret]', // one\r\n  # two\r\n  'ab', '[REDACTED:secret]'];",
                2,
            ),
            ("\"tokens\": [// list\n\"FAKE1234\"]", "\"tokens\": [// list\n\"[REDACTED:secret]\"]", 1),
            // A string that opens a list. The scan does not start again in it.
            (
                "tokens: [ # a\n\"secret: [ # b\",\n\"FAKE1234\"\n]",
                "tokens: [ # a\n\"secret: [ # b\",\n\"[REDACTED:secret]\"\n]",
                1,
            ),
            // A string that reads as a member with a comment, below a name, is replaced once.
            ("secrets:\n  a: 1\n  tokens: [ # a\n  ,\"ab: FAKE1234 # b\"]", "secrets:\n  a: 1\n  tokens: [ # a\n  ,\"[REDACTED:secret]\"]", 1),
            // The line where a scan stops can open the next list.
            (
                "tokens: [ # a\n\"FAKE1234\"\n# b\n],\nkeys: 1, tokens: [ # c\n'FAKE5678']",
                "tokens: [ # a\n\"[REDACTED:secret]\"\n# b\n],\nkeys: 1, tokens: [ # c\n'[REDACTED:secret]']",
                2,
            ),
            ("tokens: [ # a\n, tokens: [ # b\n\"FAKE1234\"]", "tokens: [ # a\n, tokens: [ # b\n\"[REDACTED:secret]\"]", 1),
            ("names: [ # list\n  \"abcd1234\"\n]", "names: [ # list\n  \"abcd1234\"\n]", 0),
            ("max_tokens: [ # list\n  \"abcd1234\"\n]", "max_tokens: [ # list\n  \"abcd1234\"\n]", 0),
        ]);
    }

    #[test]
    fn a_block_that_only_the_last_rules_see_is_covered() {
        check(&[
            // The name is not first on its line.
            (
                "kubectl patch x -p 'token: |-\n  FAKE1234'\nls",
                "kubectl patch x -p 'token: |-\n  [REDACTED:secret]'\nls",
                1,
            ),
            (
                "YAML=\"db_password: >2\r\n  FAKE1234\r\n\r\n  FAKE5678\r\n\"\r\n  ls",
                "YAML=\"db_password: >2\r\n  [REDACTED:secret]\r\n\r\n  [REDACTED:secret]\r\n\"\r\n  ls",
                2,
            ),
            // With a literal line break, and JSON around the block.
            (
                r#"curl -d '{"yaml":"token: |\n  FAKE1234"}'"#,
                r#"curl -d '{"yaml":"token: |\n  [REDACTED:secret]"}'"#,
                1,
            ),
            (r#"x "{'token: |\n  FAKE one\"}"#, r#"x "{'token: |\n  [REDACTED:secret]\"}"#, 1),
            (
                r"printf 'user: bob\ntoken: |\n  FAKE1234\n' > f",
                r"printf 'user: bob\ntoken: |\n  [REDACTED:secret]\n' > f",
                1,
            ),
        ]);
        for text in [
            "x 'token: |\nls",
            "x 'token: |\n  abc\nls -la",
            "token: |\n\tsome text",
            "x 'tokenizer: |\n  some text",
            "x 'user: |\n  some text",
            "x 'token |\n  some text",
            "Unexpected token: >\n  at some_text",
            "if token > 5 ||\n  some_text",
            "- 'token: |\n  user: some text",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    /// Not all white space before a value is a space.
    #[test]
    fn a_block_line_that_starts_with_other_white_space_is_covered() {
        check(&[
            ("x 'token: |\n  \rabcdé\n", "x 'token: |\n  \r[REDACTED:secret]\n", 1),
            ("token: |\\n  \rabcdé", "token: |\\n  \r[REDACTED:secret]", 1),
            ("x 'token: |\n \x0cabcdefg", "x 'token: |\n \x0c[REDACTED:secret]", 1),
        ]);
        // A tab in the indent, and a value that ends like a name.
        for text in ["x 'token: |\n  \tsome text", "x 'token: |\n  \r\tsome text", "x 'token: |\n  \rTOKEN=\\\nabc"] {
            assert_eq!(clean(text), (text.into(), 0), "{text:?}");
        }
    }

    #[test]
    fn a_block_ends_at_the_quote_before_its_name() {
        check(&[
            (
                r#"curl -d "token: |\n  FAKE1234" http://x"#,
                r#"curl -d "token: |\n  [REDACTED:secret]" http://x"#,
                1,
            ),
            (
                r#"curl -d '{"yaml":"token: |\n  FAKE1234"}' http://x"#,
                r#"curl -d '{"yaml":"token: |\n  [REDACTED:secret]"}' http://x"#,
                1,
            ),
            (
                r#"curl -d "{\"yaml\":\"token: |\n  FAKE1234\"}" http://x"#,
                r#"curl -d "{\"yaml\":\"token: |\n  [REDACTED:secret]\"}" http://x"#,
                1,
            ),
            (
                "kubectl patch secret x -p 'token: |\n  FAKE1234' -n prod\n  some text",
                "kubectl patch secret x -p 'token: |\n  [REDACTED:secret]' -n prod\n  some text",
                1,
            ),
            (r"printf 'token: |\n  FAKE1234' > f", r"printf 'token: |\n  [REDACTED:secret]' > f", 1),
            // The quote before a quoted name is no end.
            (
                "x '\"token\": |\n  some \"text\" here\n  FAKE1234'",
                "x '\"token\": |\n  some \"text\" here\n  [REDACTED:secret]'",
                1,
            ),
            // The next block starts on the line on which the first one ends.
            (
                "x 'token: |\n  FAKE1234' 'password: |\n  FAKE5678' y",
                "x 'token: |\n  [REDACTED:secret]' 'password: |\n  [REDACTED:secret]' y",
                2,
            ),
        ]);
    }

    #[test]
    fn list_items_on_their_own_lines_are_covered() {
        check(&[
            (
                "tokens: [\n  FAKE1234a, # one\n  FAKE5678b\n]\nend",
                "tokens: [\n  [REDACTED:secret], # one\n  [REDACTED:secret]\n]\nend",
                2,
            ),
            (
                "API_TOKENS=(\n  FAKE1234a\n  \"FAKE one\" 'FAKE two'\n  ab\n)\nabcd1234",
                "API_TOKENS=(\n  [REDACTED:secret]\n  \"[REDACTED:secret]\" '[REDACTED:secret]'\n  ab\n)\nabcd1234",
                3,
            ),
            // Behind strings that rule 5 has replaced.
            ("tokens = [\n  'FAKE one',\n  FAKE1234a]", "tokens = [\n  [REDACTED:secret],\n  [REDACTED:secret]]", 2),
            (
                r"printf 'tokens: [\n  # one\n  FAKE1234a,\n  FAKE5678b\n]\n'",
                r"printf 'tokens: [\n  # one\n  [REDACTED:secret],\n  [REDACTED:secret]\n]\n'",
                2,
            ),
        ]);
        for text in [
            "tokens = [\n    next_token(),\n    Kind::Number,\n    12345678,\n]",
            "names=(\n  abcd1234\n)",
            "tokens = (\n  \"some text\",\n)",
            "tokens = [\n  decode64(x)\n]",
            // The first quote can close the one before.
            "x='\nTOKENS=(\n'some text'\n)",
            // Another rule can start in an item.
            "tokens = [\n  mysecret123=, some1234text\n]",
            "TOKENS=(\n  \"`some text`\" some1234text\n)",
            // Never closed.
            "Parsed tokens: [\nINFO worker1234 started job ab12cd34\nls",
            // Text joined to what another rule replaced.
            "tokens = [\n  [REDACTED:bearer]some1234text\n]",
            "tokens = [\n  [REDACTED:bearer]\"some text\"\n]",
            "TOKENS=(\n  \"abc\"some1234text\n)",
            "tokens: [\n  label: 'some text'\n]",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn a_value_behind_a_line_continuation_is_covered() {
        check(&[
            ("curl --token=\\\nFAKEhorse -v\nls", "curl --token=\\\n[REDACTED:secret] -v\nls", 1),
            ("export TOKEN=\\\r\n\"FAKE one\" \\\r\nls", "export TOKEN=\\\r\n\"[REDACTED:secret]\" \\\r\nls", 1),
        ]);
        for text in ["curl --user=\\\nsome text", "curl --token=\\\nabc some text", "curl --token=\\\n\"some text", "curl --token=\\\ntokens = [", "x='\ncurl --token=\\\n'some text'", "curl --token \\\nsome text"] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    /// A name in a value keeps its own value hidden in a compacted chat (`can_go`), and a line of
    /// a private key hides the rest of its message.
    #[test]
    fn the_last_rules_leave_what_a_compaction_needs() {
        for value in ["FAKE's1234", "FAKE\\1234", "FAKEtoken=", "FAKE password!: string", "FAKE password?: string"] {
            for text in [format!("x \"token: |\n  {value}\nend"), format!("password: str = (\"{value}\")")] {
                assert!(clean(&text).0.contains(value), "{text} -> {}", clean(&text).0);
            }
        }
        // A line of a key leaves a marker that `holds_key_line` knows.
        let key_line = "FAKEbod1".repeat(5);
        for text in [format!("x 'token: |\n  {key_line}\nend"), format!("password: str = (\"{key_line}\")")] {
            assert!(!clean(&text).0.contains("FAKE") && holds_key_line(&clean(&text).0), "{text} -> {}", clean(&text).0);
        }
    }

    /// Without its quote or name, another rule would show more when a chat is compacted.
    #[test]
    fn a_member_that_another_rule_can_start_in_is_kept() {
        for value in [r#""FAKE\"12""#, "\"FAKE1234", "O'FAKE1234", "`FAKE1234`", "FAKE1234\\", "FAKEtoken="] {
            let text = format!("secrets:\n  db: {value}\nend");
            assert_eq!(clean(&text), (text.clone(), 0));
        }
    }

    #[test]
    fn what_is_no_secret_below_a_secret_name_is_kept() {
        for member in [
            "db: 5432",
            "db: 12.5",
            "on: true",
            "on: False",
            "db: null",
            "db: {}",
            "db: [ ]",
            "db: abc",
            "db: \"abc\"",
            "db: |",
            "db: >-",
            "db: # FAKE1234",
            "db: &main",
            "<<: *main",
            "db: {{ .Values.db }}",
            "db: \"{{ .Values.db | quote }}\"",
            "db: ${{ vars.DB }}",
            "db: ${DB_PASS}",
            "db: $DB_PASS",
            "db: string",
            "db: https://vault.example.com/db",
            "db: arn:aws:iam::1234:role/db",
            "db: ./db.txt",
            "db: ~/db.txt",
            "db: /run/db.txt",
            // They name or describe a secret.
            "name: regcred",
            "- name: regcred",
            "\"key\": tls.key",
            "file: my-db.txt",
            "path: certs/db",
            "environment: DB_PASS",
            "source: db_pass",
            "target: db_pass",
            "type: Opaque",
            "format: base64",
            "description: The login",
            "description: 'GitHub token used to push'",
            "name: my-db-credentials",
            "\"name\": my-db-credentials",
            "'description': 'The login'",
            "$ref: common.yml",
            "in: header",
            "title: The login",
            "repository: org/app",
            "tag: v1.2.3-rc1",
            "db: \"#/components/db\"",
            "db: !Ref MyDbResource",
            "db: !Sub my-db-login",
            "db: 128Mi",
            "db: 100m",
            "db: 1.5Gi",
            // Rule 5 has judged it, and what it kept has to stay (see `is_judged_by_rule_5`), unless it
            // took the name, as that of a first member.
            "password: ab horse",
            // The start of a map or a list.
            "db: [ // note",
            "db: { // note",
            "db: [#note",
            // No members.
            "see http://example.com",
            "a word: here",
            "at parse(a.js:1:2)",
        ] {
            let text = format!("secrets:\n  a: 1\n  {member}\nend");
            assert_eq!(clean(&text), (text.clone(), 0));
            // Rule 5 takes the name of the first member, and nothing else goes.
            if member.starts_with("password") {
                continue;
            }
            for heading in ["secrets:", "token: # note", "a: 1\r\ndb_password:", "\"api-key\":"] {
                let text = format!("{heading}\n  {member}\nend");
                let (most, count) = redact_most(&text);
                let (expected, count) = run_passes(most, count, &[redact_annotated_and_emphasized]);
                assert_eq!(clean(&text), (restore_code(expected).into_owned(), count));
            }
        }
        for heading in ["tokenizer:", "max_tokens:", "secretName:", "secretsManager:", "Enter password:", "key:", "monkey:", "secrets: x", "secrets", "# secrets:"] {
            let text = format!("{heading}\n  a: 1\n  db: abcd1234\nend");
            assert_eq!(clean(&text), (text.clone(), 0));
        }
        for text in [
            "secrets:\n  a: 1\nother:\n  db: abcd1234",
            "  secrets:\n    a: 1\n  db: abcd1234",
            "  secrets:\n    a: 1\n- db: abcd1234",
        ] {
            assert_eq!(clean(text), (text.into(), 0));
        }
        // Prose behind a word that rule 5 took below a heading.
        check(&[
            ("secrets:\n  These are read from the vault", "secrets:\n  [REDACTED:secret] are read from the vault", 1),
            ("secrets:\n  `user_x` = >-\n  ab", "secrets:\n  [REDACTED:secret] = >-\n  ab", 1),
        ]);
    }

    /// Hidden before names below a heading were looked for. A value found there must not take
    /// the quote or the end that another rule needs.
    #[test]
    fn a_name_in_a_member_below_a_heading_keeps_its_value_hidden() {
        for text in [
            "secret:\n  settings.py: |\n    app.config['SECRET_KEY'] = 'FAKE1234'",
            "secrets:\n  a.sh: |\n    os.environ[\"DB_PASSWORD\"] = \"FAKE1234\"\n  b: c",
            "tokens:\n  a: >-\n    $config['password'] = 'FAKE1234';",
            "secrets:\n  owner: O'Brien, cfg['token'] = FAKEa1234",
            "secrets:\n  let a: &'static str = \"abcd\"; cfg['token'] = \"FAKEa1234\";",
            "password:\n  a: &'static str = \"abcd\", b['token'] = \"FAKEa1234\"",
            "secrets:\n  api_token: FAKE1234\n  db_password: FAKE5678",
            // The value that is found below the heading ends at, or holds, another name.
            "password:\ntoken: str = O'Brien, access key: [\n    \"FAKE1234\"",
            "Secrets:\ntoken: str = |\n    setenv(\"token\", \"FAKE 1234\")",
            "Secrets:\n**token**: 'abcd, cfg['token'] = 'FAKE1234'",
            "Secrets:\n**token**: 'abcd, token: str = 'FAKE 1234'",
            "Secrets:\ntoken: str = |\n  \"abcd\"x['token'] = \"\"\"FAKE1\n2\"\"\"",
            "password:\n a: b\n token: &'static str = &'static str; cfg['token'] = 'FAKE1234'",
            "Secrets:\nsetenv('token', 'abcd')cfg['token'] = 'FAKE1234'",
        ] {
            let out = clean(text).0;
            assert!(!out.contains("FAKE"), "{text}\n-> {out}");
            check_second_pass(text);
        }
    }

    #[test]
    fn a_bare_value_after_a_quoted_name_is_covered_if_it_looks_generated() {
        check(&[
            (r#""api_key": fakevalue0123"#, r#""api_key": [REDACTED:secret]"#, 1),
            ("{'password': fake!value0, n: 1}", "{'password': [REDACTED:secret], n: 1}", 1),
            (r#""{\"token\":fakevalue0123}""#, r#""{\"token\":[REDACTED:secret]}""#, 1),
        ]);
    }

    #[test]
    fn a_bare_value_is_read_to_its_real_end() {
        check(&[
            (r"password=fake\ value\ 2 next", "password=[REDACTED:secret] next", 1),
            ("token=$(echo FAKE VALUE | tr a b) next", "token=[REDACTED:secret] next", 1),
            ("token=$(echo $(echo a) FAKE); next", "token=[REDACTED:secret] next", 1),
            (r#"token="$(echo "FAKE VALUE")" next"#, "token=[REDACTED:secret] next", 1),
            ("token=$(echo FAKE VALUE", "token=[REDACTED:secret]", 1),
            // Text after the `$(...)` belongs to the quoted value as well.
            (r#"{"password": "$(DB_USER)-FAKE", "n": 1}"#, r#"{"password": [REDACTED:secret], "n": 1}"#, 1),
            (r#"password := \"$(A)F\\\"TAIL\" x"#, "password := [REDACTED:secret] x", 1),
            (r#"password := "$(X)FAKE" x"#, "password := [REDACTED:secret] x", 1),
            (r#"password="$(echo "a b") FAKE" x"#, "password=[REDACTED:secret] x", 1),
            (r#"password="$(A)FAKE\"TAIL" x"#, "password=[REDACTED:secret] x", 1),
            (r#""{\"password\": \"$(A)F\\\"TAIL\"}""#, r#""{\"password\": [REDACTED:secret]}""#, 1),
            ("password=\"$(A) FAKE", "password=[REDACTED:secret]", 1),
            (r#"token=abcd"FAKE VALUE" next"#, "token=[REDACTED:secret] next", 1),
            (r#"token=abcd\"FAKE VALUE\" next"#, "token=[REDACTED:secret] next", 1),
            (r#"token=abcd"FAKE"tail next"#, "token=[REDACTED:secret] next", 1),
            (r#"token=abcd"FAKE pass 1234"tail next"#, "token=[REDACTED:secret] next", 1),
            (r#"password=pre"mid FAKE"post next"#, "password=[REDACTED:secret] next", 1),
            (r#"password=pre\"mid FAKE\"9 next"#, "password=[REDACTED:secret] next", 1),
            ("password=pre'mid FAKE'post next", "password=[REDACTED:secret] next", 1),
            (r#"token=abcd"FAKE"!tail next"#, "token=[REDACTED:secret] next", 1),
            (r#"token=abcd"F\" VALUE" next"#, "token=[REDACTED:secret] next", 1),
            (r#"token = b"FAKE VALUE";"#, "token = [REDACTED:secret];", 1),
            (r#"{secrets: {db:"FAKE VALUE"}}"#, "{secrets: [REDACTED:secret]}}", 1),
            (r#"{secrets: {a:"FAKE VALUE"}}"#, "{secrets: [REDACTED:secret]}}", 1),
            ("password=pass'word next", "password=[REDACTED:secret] next", 1),
            (r#""password=pa'ssword" next"#, r#""password=[REDACTED:secret]" next"#, 1),
            ("token=AKIAIOSFODNN7EXAMPLE\"FAKE VALUE\"", "token=[REDACTED:secret]", 2),
        ]);
    }

    #[test]
    fn an_encoded_line_break_after_a_string_ends_the_value() {
        // No second pass: it takes the text joined to a marker, as after any string.
        for (text, expected) in [
            // An encoded line break or tab after a string is no part of the value.
            (r#"token=x"FAKE"\ncurl host"#, r"token=[REDACTED:secret]\ncurl host"),
            (r#"token=x\\\"FAKE\\\"\\u000acurl host"#, r"token=[REDACTED:secret]\\u000acurl host"),
            (r#"token=x"FAKE"\r\ncurl host"#, r"token=[REDACTED:secret]\r\ncurl host"),
            (r#"token=x"FAKE"\u0009curl host"#, r"token=[REDACTED:secret]\u0009curl host"),
            (r"token=pa'ss\tcurl host", r"token=[REDACTED:secret]\tcurl host"),
            (r#"token=x"FAKE\ncurl "host""#, r#"token=[REDACTED:secret]\ncurl "host""#),
            (r#"token="FAKE\ncurl host"#, r"token=[REDACTED:secret]\ncurl host"),
            (r"token=$(echo FAKE\ncurl host", r"token=[REDACTED:secret]\ncurl host"),
            (r"token := fakevalue0123\ncurl host", r"token := [REDACTED:secret]\ncurl host"),
            // Before a string it can be a real backslash.
            (r"password=abc\nde next", "password=[REDACTED:secret] next"),
        ] {
            assert_eq!(clean(text), (expected.into(), 1), "{text}");
        }
    }

    #[test]
    fn a_prompt_before_an_encoded_line_break_hides_nothing_after_it() {
        for line_break in [r"\n", r"\\n", r"\u000a", r"\\u000a", r"\r\n", r"\t"] {
            for quote in ["\"", r#"\""#, r#"\\\""#] {
                let prompt = format!("echo {quote}token: {quote}{line_break}curl one{line_break}ls two");
                assert_eq!(clean(&prompt), (prompt.clone(), 0));
                let after = format!("{line_break}curl one{line_break}ls two");
                let (out, _) = clean(&format!("echo {quote}password: $PASS{quote}{after}"));
                assert!(out.ends_with(&after), "{quote}{line_break}: {out}");
            }
        }
    }

    #[test]
    fn a_quote_that_is_never_closed_hides_the_rest_of_the_line() {
        check(&[
            ("password=\"fake value\nnext", "password=[REDACTED:secret]\nnext", 1),
            ("password: 'fake value\r\nnext", "password: [REDACTED:secret]\r\nnext", 1),
            (r#"{"password": "fake value"#, r#"{"password": [REDACTED:secret]"#, 1),
            (r#""{\"password\": \"fake value"#, r#""{\"password\": [REDACTED:secret]"#, 1),
            (r#"{"password": "/fake+value"#, r#"{"password": [REDACTED:secret]"#, 1),
            (r#""{\"password\": \"+fake/value"#, r#""{\"password\": [REDACTED:secret]"#, 1),
            ("it's password: 'fake value", "it's password: [REDACTED:secret]", 1),
            ("password='.fake value", "password=[REDACTED:secret]", 1),
            ("password=\" fake value", "password=[REDACTED:secret]", 1),
            ("password=\",fake value", "password=[REDACTED:secret]", 1),
        ]);
    }

    #[test]
    fn a_quoted_name_that_the_bearer_rule_took_in_part_still_hides_its_value() {
        check(&[
            (r#"{"Bearer access_token": "FAKE VALUE"}"#, r#"{"Bearer [REDACTED:bearer]": [REDACTED:secret]}"#, 2),
            (r#""{\"Bearer access_token\":\"FAKE VALUE\"}""#, r#""{\"Bearer [REDACTED:bearer]\":[REDACTED:secret]}""#, 2),
        ]);
    }

    #[test]
    fn aws_configure_does_not_show_the_secret() {
        check(&[
            (
                "AWS Secret Access Key [None]: FAKE_VALUE_0123\nDefault region name [None]: x",
                "AWS Secret Access Key [None]: [REDACTED:secret]\nDefault region name [None]: x",
                1,
            ),
            (
                "AWS Secret Access Key [****************FAKE]: FAKE_VALUE_0123",
                "AWS Secret Access Key [****************FAKE]: [REDACTED:secret]",
                1,
            ),
            (
                "AWS Secret Access Key [None]: \nDefault region name [None]: x",
                "AWS Secret Access Key [None]: \nDefault region name [None]: x",
                0,
            ),
            (
                "aws configure set aws_secret_access_key FAKE_VALUE_0123 --profile x",
                "aws configure set aws_secret_access_key [REDACTED:secret] --profile x",
                1,
            ),
            (
                "aws configure set aws_session_token 'FAKE VALUE'",
                "aws configure set aws_session_token [REDACTED:secret]",
                1,
            ),
        ]);
    }

    #[test]
    fn ordinary_code_and_output_is_kept() {
        for text in [
            // Rust
            r#"Self::Token => "token","#,
            r#"println!("token={}", t);"#,
            "error[E0425]: cannot find value `token` in this scope\n  |\n12 |     f(token)\n",
            "fn next_token(&mut self) -> Option<Token> {",
            "Token => 5,",
            // Go
            "token := getToken(ctx)",
            r#"token := r.Header.Get("X-Id")"#,
            "tokens := []string{}",
            "secret, err := load(path)",
            "token := cfg.Token",
            "for i, token := range tokens {",
            // Ruby, PHP, JavaScript
            ":tokens => 5",
            "'token' => null, 'password' => $password2,",
            "'secret' => env('APP_ID'),",
            "tokens.map(token => token.id)",
            "tokens.map(token => f(token, 12345678))",
            // JSON, YAML
            "tokens: [1, 2]",
            "tokens: []",
            r#"tokens: ["a", "b"]"#,
            r#"{"max_tokens": 4096, "secret": {"name": "bob"}}"#,
            r#"token: {"id": 5}"#,
            "tokens: |\nnext: 1",
            // Shell, prose, Markdown
            r#"read -p "Token:" -s value"#,
            r#"echo "Token:">&2"#,
            r#"print("token: "+t)"#,
            r#"print("token:", t)"#,
            "the 'token' isn't valid",
            r#"the "password": it isn't set"#,
            "- **token**: see below",
            "aws configure set region us-east-1",
            "Secret Access Key [see below]",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
        // An unquoted value goes, as before, but not the string or text after it.
        check(&[
            (r#"token = os.getenv("NAME_1")"#, r#"token = [REDACTED:secret]"NAME_1")"#, 1),
            (r#"token = config["name"]"#, r#"token = [REDACTED:secret]"name"]"#, 1),
            ("curl -H 'x-token: fake' -d 'name'", "curl -H 'x-token: [REDACTED:secret]' -d 'name'", 1),
            (r#""token=fake"+name+"x""#, r#""token=[REDACTED:secret]"+name+"x""#, 1),
            (r#"["token=fake", "name"]"#, r#"["token=[REDACTED:secret]", "name"]"#, 1),
            ("token: user's key doesn't match", "token: [REDACTED:secret] key doesn't match", 1),
        ]);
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
            ("https://bob:FAKEPASS@host/ next", "https://bob:[REDACTED:secret]@host/ next", 1),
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

    /// PGP writes `BLOCK` behind the name of the key.
    #[test]
    fn a_pgp_private_key_block_is_replaced() {
        const BEGIN: &str = "-----BEGIN PGP PRIVATE KEY BLOCK-----";
        const END: &str = "-----END PGP PRIVATE KEY BLOCK-----";
        let whole = format!("before\n{BEGIN}\nComment: x\n\nFAKEBODY\n=FAKE\n{END}\nafter");
        let truncated = format!("before\n{BEGIN}\n\nFAKEBODY");
        check(&[
            (&whole, "before\n[REDACTED:private-key]\nafter", 1),
            (&truncated, "before\n[REDACTED:private-key]", 1),
        ]);
        let cut = format!("FAKEBODY\n=FAKE\n{END}\nafter");
        assert_eq!(clean(&restore_key_start(&cut)), ("[REDACTED:private-key]\nafter".into(), 1));
        for label in ["PGP PUBLIC KEY BLOCK", "PGP MESSAGE", "PRIVATE KEY BLOCKS", "PRIVATE BLOCK"] {
            let text = format!("-----BEGIN {label}-----\nbody\n-----END {label}-----\nafter");
            assert_eq!(clean(&text), (text.clone(), 0));
        }
    }

    #[test]
    fn redaction_is_idempotent() {
        let (once, _) = clean("password=hunter22hunter AKIAIOSFODNN7EXAMPLE");
        let (twice, n) = clean(&once);
        assert_eq!(once, twice);
        assert_eq!(n, 0);
    }

    #[test]
    fn a_key_without_its_start_is_replaced_with_all_before_it() {
        for (cut, rest) in [
            ("FAKEBODY\nFAKEBODYend=\n-----END RSA PRIVATE KEY-----\nafter\n", "\nafter\n"),
            ("FAKEBODY\n-----END EC PRIVATE KEY-----\n", "\n"),
            ("FAKEBODY\n-----END OPENSSH PRIVATE KEY-----", ""),
            ("FAKEBODY\n-----END PRIVATE KEY-----\n", "\n"),
            // Only the end marker is left.
            ("-----END PRIVATE KEY-----\nafter", "\nafter"),
            // Nothing tells the output before the key from the key.
            ("FAKEBODY first\n$ cat key\nFAKEBODY\n-----END RSA PRIVATE KEY-----\nafter", "\nafter"),
            // The row limit can cut inside the first line.
            ("IN RSA PRIVATE KEY-----\nFAKEBODY\n-----END RSA PRIVATE KEY-----\nafter", "\nafter"),
            // On one line, as in JSON or an environment variable.
            (r#"FAKEBODY\nFAKEBODY\n-----END PRIVATE KEY-----\n", "id": 1"#, r#"\n", "id": 1"#),
            // Prefixes, as from `grep -n` or `docker compose logs`.
            ("7:FAKEBODY\n8:-----END RSA PRIVATE KEY-----\n9:after", "\n9:after"),
            ("web-1  | FAKEBODY\nweb-1  | -----END RSA PRIVATE KEY-----\nweb-1  | after", "\nweb-1  | after"),
            // Other blocks before the end marker are not the start of the key.
            ("-----BEGIN CERTIFICATE-----\nFAKEBODY\n-----END PRIVATE KEY-----\nafter", "\nafter"),
            ("FAKEBODY\n-----END CERTIFICATE-----\nFAKEBODY\n-----END PRIVATE KEY-----\nafter", "\nafter"),
        ] {
            assert_eq!(clean(&restore_key_start(cut)), (format!("[REDACTED:private-key]{rest}"), 1), "{cut}");
        }
    }

    #[test]
    fn every_key_without_its_start_is_replaced() {
        const KEY: &str = "[REDACTED:private-key]";
        let whole = "-----BEGIN EC PRIVATE KEY-----\nWHOLE\n-----END EC PRIVATE KEY-----";
        let cut = "FAKEBODY\n-----END RSA PRIVATE KEY-----";
        for (output, expected, hits) in [
            // As from `tail a.pem b.pem`.
            (format!("==> a <==\n{cut}\n\n==> b <==\n{cut}\nafter"), format!("{KEY}\n{KEY}\nafter"), 2),
            (format!("{cut}\n{cut}\n{cut}\nafter"), format!("{KEY}\n{KEY}\n{KEY}\nafter"), 3),
            (format!("before\n{whole}\nmid\n{cut}\nafter"), format!("before\n{KEY}\n{KEY}\nafter"), 2),
            (format!("before\n{whole}\nmid\n-----END PRIVATE KEY-----\n"), format!("before\n{KEY}\n{KEY}\n"), 2),
            (format!("{cut}\nmid\n{whole}\nafter"), format!("{KEY}\nmid\n{KEY}\nafter"), 2),
            (format!("{cut}\nmid\n{whole}\n{cut}\nafter"), format!("{KEY}\nmid\n{KEY}\n{KEY}\nafter"), 3),
            // A last key without its end stays one for `redact`.
            (format!("{whole}\n{cut}\nmid\n-----BEGIN PRIVATE KEY-----\nFAKEBODY"), format!("{KEY}\n{KEY}\nmid\n{KEY}"), 3),
            // On one line there is no line break to keep.
            (format!("{} {} after", cut.replace('\n', " "), cut.replace('\n', " ")), format!("{KEY}{KEY} after"), 2),
        ] {
            assert_eq!(clean(&restore_key_start(&output)), (expected, hits), "{output}");
        }
    }

    #[test]
    fn whole_keys_stay_as_they_are_next_to_one_without_its_start() {
        let whole = "-----BEGIN EC PRIVATE KEY-----\nWHOLE\n-----END EC PRIVATE KEY-----";
        assert_eq!(
            restore_key_start(&format!("a\n{whole}\nb\n{whole}\nFAKEBODY\n-----END PRIVATE KEY-----\nc\n{whole}\nd")),
            format!("a\n{whole}\nb\n{whole}\n-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----\nc\n{whole}\nd")
        );
    }

    #[test]
    fn output_without_a_cut_key_is_not_copied() {
        for text in [
            "",
            "plain output\n",
            "before\n-----BEGIN RSA PRIVATE KEY-----\nFAKEBODY\n-----END RSA PRIVATE KEY-----\nafter",
            // Its end marker cannot share dashes with the start, as for `redact`.
            "before\n-----BEGIN PRIVATE KEY-----END PRIVATE KEY-----\nFAKEBODY",
            "before\n-----BEGIN RSA PRIVATE KEY-----\nFAKEBODY",
            "FAKEBODY\n-----END CERTIFICATE-----\n",
            "FAKEBODY\n-----END PUBLIC KEY-----\n",
            "FAKEBODY\n-----END RSA PRIVATE KEY----\n",
            "FAKEBODY\n-----END my PRIVATE KEY-----\n",
        ] {
            assert!(matches!(restore_key_start(text), Cow::Borrowed(same) if same == text), "{text}");
        }
    }

    #[test]
    fn redact_alone_keeps_text_before_a_mentioned_end_marker() {
        let text = "The file must finish with\n-----END RSA PRIVATE KEY-----\nand a line break.";
        assert_eq!(clean(text), (text.into(), 0));
    }

    #[test]
    fn a_marker_after_or_inside_a_private_key_does_not_keep_the_key() {
        let start = "x\n-----BEGIN RSA PRIVATE KEY-----\nFAKEBODY1\n";
        let truncated = format!("{start}$ env\npassword=[REDACTED:secret]\n");
        let whole = format!("{start}[REDACTED:secret]\nFAKEBODY2\n-----END RSA PRIVATE KEY-----\nafter");
        check(&[
            (&truncated, "x\n[REDACTED:private-key]", 1),
            (&whole, "x\n[REDACTED:private-key]\nafter", 1),
        ]);
    }

    #[test]
    fn a_value_set_by_an_index_or_a_call_is_covered() {
        check(&[
            ("$config['password'] = 'FAKE VALUE 0123';", "$config['password'] = [REDACTED:secret];", 1),
            (r#"os.environ["API_TOKEN"]="FAKE_VALUE_0123""#, r#"os.environ["API_TOKEN"]=[REDACTED:secret]"#, 1),
            (r#"\"cfg[\"token\"] = \"FAKE VALUE\"\""#, r#"\"cfg[\"token\"] = [REDACTED:secret]\""#, 1),
            ("cfg['token'] = fakevalue0123;", "cfg['token'] = [REDACTED:secret];", 1),
            ("define('DB_PASSWORD', 'FAKE_VALUE_0123');", "define('DB_PASSWORD', [REDACTED:secret]);", 1),
            // As in `wp-config.php`.
            ("define( 'DB_PASSWORD', 'FAKE VALUE' );", "define( 'DB_PASSWORD', [REDACTED:secret] );", 1),
            (r#"os.Setenv("API_TOKEN", "FAKE_VALUE_0123")"#, r#"os.Setenv("API_TOKEN", [REDACTED:secret])"#, 1),
            (r#"setenv("API_TOKEN","FAKE VALUE",1);"#, r#"setenv("API_TOKEN",[REDACTED:secret],1);"#, 1),
            (r#"os.putenv("API_TOKEN", "FAKE VALUE")"#, r#"os.putenv("API_TOKEN", [REDACTED:secret])"#, 1),
        ]);
    }

    #[test]
    fn a_name_with_a_space_hides_a_value_that_is_quoted_or_looks_generated() {
        check(&[
            ("API KEY = FAKE_VALUE_0123", "API KEY = [REDACTED:secret]", 1),
            ("api key: 'FAKE VALUE' x", "api key: [REDACTED:secret] x", 1),
            ("Secret Access Key: FAKE_VALUE_0123.", "Secret Access Key: [REDACTED:secret]", 1),
            ("Secret key := \"/FAKE+VALUE\"", "Secret key := [REDACTED:secret]", 1),
            (r#"{"API Key": "FAKE VALUE", "n": 1}"#, r#"{"API Key": [REDACTED:secret], "n": 1}"#, 1),
        ]);
    }

    #[test]
    fn a_string_in_triple_quotes_is_covered() {
        check(&[
            (r#"password = """FAKE VALUE 0123""" x"#, "password = [REDACTED:secret] x", 1),
            ("password = '''FAKE 'VALUE' 0123''' x", "password = [REDACTED:secret] x", 1),
            ("token = \"\"\"\nFAKE_1\n\nFAKE_2\n\"\"\"\nn = 1", "token = [REDACTED:secret]\nn = 1", 1),
            ("\"token\": \"\"\"\nFAKE_1\n\"\"\"\nn = 1", "\"token\": [REDACTED:secret]\nn = 1", 1),
            (r#"token: """FAKE \""" VALUE""" x"#, "token: [REDACTED:secret] x", 1),
            // Without an end, its line goes.
            ("token = \"\"\"FAKE VALUE\nn = 1", "token = [REDACTED:secret]\nn = 1", 1),
        ]);
    }

    #[test]
    fn a_pair_in_reverse_or_encoded_for_a_url_is_covered() {
        check_keys(&[
            ("KEY%3Afake_value_0123", "KEY%3A[REDACTED:secret]", 2),
            ("https://host/?c=KEY%3afake%2Fvalue&n=1 x", "https://host/?c=KEY%3a[REDACTED:secret]&n=1 x", 2),
            ("KEY%3A443", "KEY%3A443", 1),
            ("KEY%2F20130524%2Fus-east-1", "KEY%2F20130524%2Fus-east-1", 1),
        ]);
        let rows = [
            ("SECRET40:KEY", "[REDACTED:secret]:KEY", 2),
            ("Secret,Access key ID\r\nSECRET40,KEY\r\n", "Secret,Access key ID\r\n[REDACTED:secret],KEY\r\n", 2),
            (r#"client("SECRET40", "KEY")"#, r#"client("[REDACTED:secret]", "KEY")"#, 2),
            ("SECRET40 KEY SECRET40 KEY", "[REDACTED:secret] KEY [REDACTED:secret] KEY", 4),
            ("KEY SECRET40 KEY SECRET40", "KEY [REDACTED:secret] KEY [REDACTED:secret]", 4),
            ("SECRET40 KEY:fake_value_0123", "[REDACTED:secret] KEY:[REDACTED:secret]", 3),
            // Longer or shorter text is something else, as is a commit id.
            ("xSECRET40 KEY", "xSECRET40 KEY", 1),
            ("0123456789abcdef0123456789abcdef01234567 KEY", "0123456789abcdef0123456789abcdef01234567 KEY", 1),
            ("0123456789abcdef0123456789abcdef01234567,KEY", "0123456789abcdef0123456789abcdef01234567,KEY", 1),
        ];
        for (text, expected, hits) in rows {
            let text = text.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
            let expected = expected.replace("KEY", AWS_MARKER).replace("SECRET40", AWS_SECRET);
            check(&[(&text, &expected, hits)]);
        }
    }

    #[test]
    fn text_that_only_looks_like_the_new_forms_is_kept() {
        for text in [
            r#"get("token", "none")"#,
            r#"redefine("token", "none")"#,
            "arr['token'] = count",
            "arr['token'] = count + 12345678",
            r#"if cfg["token"] == "none" {"#,
            r#"define("API_TOKEN", getenv("APP_ID_12"));"#,
            "Secret key: rotated yesterday",
            "Create an API key: go to the console, then copy it.",
            "The API key is stored in the keychain; an API key = a password.",
            "the access key expired in 2024",
            r#"read -p "API key: " value; echo "done""#,
            "Monkey key: fakevalue0123",
            "\"\"\"Get the token:\"\"\"\nx = 1\n\"\"\"Other\"\"\"",
            "\"\"\"\nReturns:\n    token:\n\"\"\"\nx = 1\n\"\"\"Other\"\"\"",
            r#"token = """""" + x"#,
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn an_aws_secret_is_replaced_when_a_named_value_takes_its_key_id() {
        for text in [
            r#"Access key: "KEY " SECRET40"#,
            "access key: \"id: KEY\"\nSECRET40",
            r#"API key: "prod KEY" SECRET40"#,
            "API key: \"prod:KEY\nSECRET40\"",
            r#"setenv('token', "=KEY"SECRET40"#,
            r#"aws_access_key: "prod KEY" SECRET40"#,
            r#"{"aws_access_key": "prod KEY", "SECRET40"}"#,
            "aws_access_key=prod:KEY SECRET40",
        ] {
            let text = text.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
            let (out, _) = clean(&text);
            assert!(!out.contains("FAKE"), "{text} -> {out}");
            check_second_pass(&text);
        }
    }

    #[test]
    fn a_value_after_a_type_annotation_is_covered() {
        for (text, expected) in [
            (r#"password: str = "FAKE VALUE""#, "password: str = [REDACTED:secret]"),
            ("password: str = 'FAKE_VALUE_0123'  # note", "password: str = [REDACTED:secret]  # note"),
            (r#"API_KEY: str | None = "FAKE VALUE""#, "API_KEY: str | None = [REDACTED:secret]"),
            (r#"def f(token: str = "FAKE VALUE", n=1):"#, "def f(token: str = [REDACTED:secret], n=1):"),
            ("token: str = \"\"\"FAKE\n1\"\"\"\nn = 1", "token: str = [REDACTED:secret]\nn = 1"),
            ("tokens: set = ['FAKE 1', 'FAKE 2']", "tokens: set = [[REDACTED:secret]]"),
        ] {
            assert_eq!(clean(text), (expected.into(), 1), "{text}");
            check_second_pass(text);
        }
        for text in [
            r#"token: Optional[str] = "FAKE VALUE""#,
            r#"token: Dict[str, str] = "FAKE VALUE""#,
            r#"private password: string = "FAKE VALUE";"#,
            r#"let token: &str = "FAKE VALUE";"#,
            r#"token: std::string::String = "FAKE VALUE";"#,
            r#"val token: String? = "FAKE VALUE""#,
        ] {
            assert!(!clean(text).0.contains("FAKE"), "{text} -> {}", clean(text).0);
            check_second_pass(text);
        }
        for text in [
            r#"token: int == "none""#,
            r#"token: a b = "none""#,
            "token: str = get_token()",
            "token: int\nname = \"bobby\"",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
        for text in [r#"def f(token: str, name="bobby"):"#, r#"def f(token: list, name: str = "bobby"):"#] {
            assert!(clean(text).0.contains("bobby"), "{text}");
        }
    }

    #[test]
    fn a_typed_string_that_only_the_last_rule_sees_is_covered() {
        for (text, expected) in [
            (r#"API key: str = "FAKE one""#, r#"API key: str = "[REDACTED:secret]""#),
            ("password?: string = 'FAKE one';", "password?: string = '[REDACTED:secret]';"),
            ("private password!: string = 'FAKE one';", "private password!: string = '[REDACTED:secret]';"),
        ] {
            assert_eq!(clean(text), (expected.into(), 1), "{text}");
            check_second_pass(text);
        }
        for text in [
            r#"password: str = (b"FAKE one")"#,
            r#"const TOKEN: [u8; 8] = *b"FAKE one";"#,
            r#"password: string = (("FAKE one"))"#,
        ] {
            assert!(!clean(text).0.contains("FAKE"), "{text} -> {}", clean(text).0);
            check_second_pass(text);
        }
        for text in [
            r#"API key: see it = "some text""#,
            r#"API key: str = "https://example.com/keys""#,
            r#"user!: string = "some text""#,
            r#"token?: "some text""#,
            r#"token: int = f("some text")"#,
            r#"token: str = ("some text""more text")"#,
            "x = '\npassword!: string = 'some text'",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn a_value_after_a_bold_name_is_covered() {
        check(&[
            ("**password:** hunter2", "**password:** [REDACTED:secret]", 1),
            ("- **Password**: correcthorse  \nnext", "- **Password**: [REDACTED:secret]  \nnext", 1),
            ("**Password:** hunter2 (old)", "**Password:** [REDACTED:secret] (old)", 1),
            ("**password:** 4711 for all", "**password:** [REDACTED:secret] for all", 1),
            ("**token:** `FAKE VALUE` here", "**token:** [REDACTED:secret] here", 1),
            ("__token:__ \"FAKE VALUE\" here", "__token:__ [REDACTED:secret] here", 1),
            ("*token:* fakevalue", "*token:* [REDACTED:secret]", 1),
            ("**API key:** FAKE_VALUE_0123 x", "**API key:** [REDACTED:secret] x", 1),
            ("**`api_key`**: `FAKE0123VALUE`", "**`api_key`**: [REDACTED:secret]", 1),
            ("**`api_key`:** hunter2", "**`api_key`:** [REDACTED:secret]", 1),
            ("**password** : hunter2", "**password** : [REDACTED:secret]", 1),
            ("**password** = hunter2", "**password** = [REDACTED:secret]", 1),
        ]);
        for text in [
            "**Token:** see below",
            "- **token**: see below",
            "**token:** `id` is short",
            "**token:** ` is a backtick",
            "**Token:**\n```bash\nls\n```",
            "**API key:** https://platform.example.com/keys/v2",
            "x = token ** 2",
            "x = token * y = 12345",
            "token *= 12345",
            "token*= 12345",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn a_value_after_a_name_in_backticks_is_covered() {
        check(&[
            ("- `API_TOKEN`: FAKE1234", "- `API_TOKEN`: [REDACTED:secret]", 1),
            ("`API_TOKEN`: `FAKE1234` (old)", "`API_TOKEN`: [REDACTED:secret] (old)", 1),
            ("`API_TOKEN` = FAKE1234", "`API_TOKEN` = [REDACTED:secret]", 1),
            ("`API_TOKEN` : FAKE1234 for all", "`API_TOKEN` : [REDACTED:secret] for all", 1),
            ("* `password`: correcthorse\r\nnext", "* `password`: [REDACTED:secret]\r\nnext", 1),
            ("SET `password` = 'FAKE VALUE' WHERE", "SET `password` = [REDACTED:secret] WHERE", 1),
            ("`config.api_token`: FAKE1234", "`config.api_token`: [REDACTED:secret]", 1),
            ("`export TOKEN`: FAKE1234", "`export TOKEN`: [REDACTED:secret]", 1),
            ("`API key`: FAKE1234", "`API key`: [REDACTED:secret]", 1),
            ("- `API_TOKEN:` FAKE1234 (old)", "- `API_TOKEN:` [REDACTED:secret] (old)", 1),
            ("`API key:` `FAKE one`", "`API key:` [REDACTED:secret]", 1),
            ("- `API_TOKEN:` FAKEsecret123=", "- `API_TOKEN:` [REDACTED:secret]", 1),
            ("`token`: FAKEé1ü", "`token`: [REDACTED:secret]", 1),
            // As after a bold name, a type alone on its line cannot be told from a password.
            ("- `token`: string", "- `token`: [REDACTED:secret]", 1),
            ("**token**: `FAKE8x token=[REDACTED:secret] b", "**token**: [REDACTED:secret][REDACTED:secret] b", 1),
            ("`token`: `curl -u FAKEuser1 -H token=FAKE1234`", "`token`: [REDACTED:secret][REDACTED:secret]", 2),
            // A value that ends like a name.
            ("`password`: FAKE1234=", "`password`: [REDACTED:secret]", 1),
            ("**`password`**: mysecret123=", "**`password`**: [REDACTED:secret]", 1),
            // A name in the value of another one has its own value.
            ("`token`:\n`password`: FAKE1234", "`token`:\n[REDACTED:secret]: [REDACTED:secret]", 2),
            ("`token`: ` **password:** `FAKE1234`", "`token`: [REDACTED:secret]", 1),
            ("`token`: `API key`: FAKE1234", "`token`: [REDACTED:secret]: [REDACTED:secret]", 2),
        ]);
        // A string after the name can hold another name, whose value goes on behind it. The
        // marker of rule 5 in `password: string` is no name.
        for text in ["`token`: \"**password**: \"FAKE VALUE\"", "`token`: 'password: string = 'FAKE VALUE'"] {
            let (out, _) = clean(text);
            assert!(!out.contains("FAKE") && !out.contains("VALUE"), "{text} -> {out}");
        }
        for text in [
            "- `token`: the access token to use",
            "- `token` (string): FAKE1234",
            "`token:` the access token to use",
            "`max_tokens:` 4096",
            "`max_tokens`: 4096",
            "`has_token`: true",
            "`export TOKEN`: sets it",
            "x=`get_token`: done now",
            "`token`: `id` is short",
            "`token`: `id[REDACTED:secret] b",
            // The marker stands on another line than the open code span.
            "`token`: `abcd and\nmore [REDACTED:secret] b",
            "`token`:\n```bash\nls\n```",
            "`token` == 12345",
            "`API key`: https://platform.example.com/keys/v2",
            "`token`, `password`: see below",
            "`token`: é",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn a_name_in_backticks_below_a_heading_keeps_its_own_value_hidden() {
        for heading in ["Secrets:\n\n", "## API tokens:\n", "**Secrets:**\n\n", "`tokens`:\r\n", "password:\n  "] {
            for entry in [
                "- `API_TOKEN`: FAKE1234\n- `DB_TOKEN`: `FAKE abcd`",
                "- `API_TOKEN`: `a`\n- `DB_TOKEN`: FAKE1234",
                "`API_TOKEN`: FAKE1234\n`DB_TOKEN` = \"FAKE abcd\"\n`password`: FAKEhorse",
                "`token`:\n`password`: FAKE1234",
                "`token`:\n**password**: FAKE1234",
                "`token`:\n\npassword: str = \"FAKE one\"",
                "**token**:\n`password`: FAKE1234",
                "`token`: `password`: FAKE1234",
                "`token:`\n`password:` FAKE1234",
                // The name at the end of the code span does not keep the text before it.
                "**token**: `FAKE1234 password: `",
                "`token`: `FAKE1234 API key: `",
                // A value that looks like a name.
                "**API_TOKEN**: `FAKE8xTokenQ9==`",
                "**API key**: `FAKE8xTokenQ9==`",
                "**API_TOKEN**: `FAKE-token-1:`",
                "**API_TOKEN**: `FAKE8xTokenQ9=`, **password**: `FAKE5token=`",
                "**API_TOKEN:** `FAKE one FAKEmysecret=`",
                "**API_TOKEN**: `X-Auth-Token:`, _password:_ `FAKEhorse5`",
                "**API_TOKEN**: `DB_PASSWORD=`, **password:** \"`FAKEhorse5`\"",
                "**API_TOKEN**: `FAKE8xTokenQ9==` for AKIAIOSFODNN7EXAMPLE see `docs`",
                "`API_TOKEN`: `FAKE8xTokenQ9==` for AKIAIOSFODNN7EXAMPLE see `docs`",
                "**API_TOKEN**: `FAKE8xTokenQ9=`, password: str = `FAKE5horse`",
                "access key: `FAKEmysecret123=`",
                "token: str = `FAKE8xTokenQ9=`",
                "setenv(\"token\", `FAKE8xTokenQ9=`)",
            ] {
                let text = format!("{heading}{entry}\nend");
                let out = clean(&text).0;
                assert!(!out.contains("FAKE") && out.ends_with("end"), "{text}\n-> {out}");
                check_second_pass(&text);
            }
        }
        // Names that are left where they are, see `emphasized_name_value`.
        check(&[("`tokens`:\n**password**:\n\nFAKE1234", "`tokens`:\n**password**:\n\n[REDACTED:secret]", 1)]);
    }

    /// Repeated without and with blanks, and below a heading.
    #[test]
    fn the_cost_of_names_in_backticks_stays_linear() {
        const REPEATS: usize = 1_000;
        let units = [
            "`token`:", "`token`:a", "`token`=", "`token`", "`token`: ", "`token`: a", "`token`: a ", "`token` = ", "`token` ",
            "`token`      ", "`token`: `", "`token`: ` ", "`token`: `a ", "`token`: a1`token`:", "`token`: \"a ", "`token`: 'a\\' ",
            "`token`:\n", "- `token`: a\n", "`token`:\n**token**:\n",
            "`token:` ", "`token:` a ", "`token:`\n", "`token`: `token: `\n", "`token`: `api key: `\n", "`token`: `token=a1b2`\n",
            "**token**: `token==`", "**token**: `token: `\n", "api key: `token=` \\` ", "**token**: `token=`a",
            "**token**: `[REDACTED:secret] token: `", "**token**: `abcd[REDACTED:secret]\n",
        ];
        for heading in ["", "Secrets:\n\n", "`tokens`:\n"] {
            for unit in units {
                let cost = |repeats: usize| {
                    let text = format!("{heading}{}", unit.repeat(repeats));
                    crate::test_cost::measure(|| redact(&text).1).1
                };
                let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
                assert!(once > REPEATS as u64 && twice <= 2 * once + 200, "{heading:?} {unit:?}: {once}, then {twice}");
            }
        }
    }

    #[test]
    fn a_name_in_the_value_of_another_name_keeps_its_own_value_hidden() {
        for text in [
            "**Token:**\nOAUTH2_TOKEN = \"\"\"FAKE VALUE\"\"\"",
            "**Password:** DB_PASSWORD_2=\"\"\"FAKE VALUE\"\"\"",
            "- **API key:** S3_API_KEY = '''FAKE_VALUE'''",
            "**Secrets:**\n\nAUTH0_SECRET = \"\"\"\nFAKE VALUE\n\"\"\"",
            "**Token:** config1.token=\"\"\"FAKE1\nFAKE2\"\"\"",
            "token: &'static str = abc0123,password := \"\"\"FAKE VALUE\"\"\"",
            r#"**Token:** OAUTH2_TOKEN: str = "FAKE VALUE""#,
            r#"password: str = FAKE0123,token: str = "FAKE VALUE""#,
            "API key: OAUTH2_TOKEN=\"\"\"FAKE VALUE\"\"\"",
            "API key: abcd1token:\"\"\"FAKE VALUE\"\"\"",
            "cfg['token'] = OAUTH2_TOKEN = \"\"\"FAKE VALUE\"\"\"",
        ] {
            let (out, hits) = clean(text);
            assert!(hits > 0 && !out.contains("FAKE"), "{text} -> {out}");
            check_second_pass(text);
        }
        check(&[("**Token:** ab12,password := \"FAKE VALUE\"", "**Token:** [REDACTED:secret]password := [REDACTED:secret]", 2)]);
    }

    #[test]
    fn an_array_type_and_a_prefixed_string_after_an_annotation_are_covered() {
        for text in [
            r#"const TOKENS: [&str; 2] = ["FAKE one", "FAKE two"];"#,
            r#"let token: [u8; 8] = "FAKE0123".into();"#,
            r#"let tokens: [T; 2] = ["FAKE one", "FAKE two"];"#,
            "let token: [char; 8] = FAKE_0123_VALUE;",
            r#"SECRET_KEY: bytes = b"FAKE VALUE""#,
            r#"password: str = f"FAKE VALUE""#,
            "password: str = r'FAKE VALUE'",
            "password: str = Rb\"\"\"FAKE VALUE\"\"\"",
            "const TOKEN: &str = r#\"FAKE VALUE\"#;",
            r#"const TOKEN: &[u8] = b"FAKE VALUE";"#,
            r#"const TOKEN: &'static str = "FAKE VALUE";"#,
            r#"const TOKENS: &[&str] = &["FAKE one", "FAKE two"];"#,
            r#"const TOKENS: &'static [&'static str] = &["FAKE one", "FAKE two"];"#,
        ] {
            assert!(!clean(text).0.contains("FAKE"), "{text} -> {}", clean(text).0);
            check_second_pass(text);
        }
        for text in [r#"token: u8; name = "bobby""#, r#"token: int = user"bobby""#] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
    }

    #[test]
    fn an_aws_secret_is_replaced_when_a_name_or_more_text_is_beside_its_key_id() {
        for text in [
            r#"token="KEY and more" SECRET40"#,
            r#"cfg['token'] = "KEY and more" SECRET40"#,
            "SECRET40 aws_access_key_id=KEY",
            "SECRET40\naws_access_key_id = KEY",
            r#"{"sk": "SECRET40", "id": "KEY"}"#,
            r#"{"id": "KEY", "sk": "SECRET40"}"#,
            r#"SECRET40 aws_access_key="prod KEY""#,
        ] {
            let text = text.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
            let (out, _) = clean(&text);
            assert!(!out.contains(AWS_SECRET), "{text} -> {out}");
            check_second_pass(&text);
        }
        for text in ["SECRET40 and KEY", "KEY and SECRET40", "SECRET40 a=b=KEY"] {
            let text = text.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
            assert_eq!(clean(&text), (text.replace(AWS, AWS_MARKER), 1), "{text}");
        }
    }

    #[test]
    fn text_joined_to_an_aws_secret_is_replaced_with_it() {
        for text in [
            // Two replacements overlap, and the second one starts first.
            r#"{access_key:KEY,password: "hunter2:SECRET40"}"#,
            "token=KEY,password: hunter2:SECRET40",
            "aws_token=KEY;secret= hunter2=SECRET40",
            r#"API key: "x KEY", token: """hunter2: SECRET40 hunter2""""#,
            r#"API key: "x KEY", token: """SECRET40 hunter2""""#,
            r#"API key: "KEY x", token: """SECRET40 hunter2""""#,
            // Rule 7 sees only what is in front of the marker.
            "$config['password'] = hunter:SECRET40 id=KEY",
            "API key: hunter:SECRET40 aws_access_key_id=KEY",
            "cfg['token'] = hunter2,SECRET40 aws_access_key_id=KEY",
            "API key: hunter2,SECRET40, id: KEY",
        ] {
            let text = text.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
            let (out, _) = clean(&text);
            assert!(!out.contains("hunter") && !out.contains(AWS_SECRET), "{text} -> {out}");
            check_second_pass(&text);
        }
        // The blank between two values stays, and so does the string after them.
        let text = r#"{token:KEY,password: "ab:SECRET40"}'x'"#.replace("KEY", AWS).replace("SECRET40", AWS_SECRET);
        check(&[(&text, "{token:[REDACTED:secret] [REDACTED:secret]}'x'", 3)]);
        // The name shows what the marker is, and code is not a value.
        check(&[
            ("API key: password=FAKE", "API key: password=[REDACTED:secret]", 1),
            ("cfg['token'] = load(token=FAKE", "cfg['token'] = load(token=[REDACTED:secret]", 1),
        ]);
    }

    /// Another form of the text was redacted first, as in a compaction.
    #[test]
    fn text_joined_to_a_removed_secret_is_replaced_with_it() {
        for (text, expected) in [
            (r#"{"password": correcthorse,<R>, "id": 1}"#, r#"{"password": <R>, "id": 1}"#),
            (r#"{"id": 1, "secret": <R>_hunter2x}"#, r#"{"id": 1, "secret": <R>}"#),
            ("**password:** correcthorse:<R> id=1", "**password:** <R> id=1"),
            ("token := correcthorse:<R> x", "token := <R> x"),
            ("cfg['token'] = ab:<R> x", "cfg['token'] = <R> x"),
            ("cfg['token'] = correcthorse<R> x", "cfg['token'] = <R> x"),
            ("cfg['token'] = <R>-correcthorse, x", "cfg['token'] = <R>, x"),
            ("cfg['token'] = ab=<R>:correcthorse x", "cfg['token'] = <R> x"),
            // Up to a name, which keeps its own value hidden.
            ("cfg['token'] = <R>-hunter2-token: x", "cfg['token'] = <R>token: x"),
            ("cfg['token'] = <R>-hunter2-api-key: x", "cfg['token'] = <R>api-key: x"),
            ("cfg['token'] = <R>-hunter2-API key: FAKE2345", "cfg['token'] = <R>API key: <R>"),
            // A name with `:=` or `=>` behind the word is a part of it.
            ("**password:** hunter2_token := swordfish<R>", "**password:** <R> := <R>"),
            ("password: str = hunter2_token => swordfish,<R>", "password: str = <R> => <R>"),
            (r#""secret":token=hunter2<R>}'swordfish'"#, r#""secret":<R>"#),
            ("password: str = <R>=correcthorse x", "password: str = <R> x"),
            // No part of the secret.
            ("cfg['token'] = decode(<R>) x", "cfg['token'] = decode(<R>) x"),
            ("cfg['token'] = $prefix:<R> x", "cfg['token'] = $prefix:<R> x"),
            ("cfg['token'] = <R>.trim() x", "cfg['token'] = <R>.trim() x"),
            ("cfg['token'] = <R>:f(x) y", "cfg['token'] = <R>:f(x) y"),
            ("setenv('token',<R>,true) x", "setenv('token',<R>,true) x"),
            (r"cfg['token'] = load\ncurl:<R> x", r"cfg['token'] = load\ncurl:<R> x"),
            (r"cfg['token'] = <R>:\ncurl x", r"cfg['token'] = <R>:\ncurl x"),
            ("cfg['token'] = Rb<R> x", "cfg['token'] = Rb<R> x"),
            ("cfg['token'] = &<R> x", "cfg['token'] = &<R> x"),
            ("cfg['token'] = é:<R> x", "cfg['token'] = <R> x"),
            ("cfg['token'] = r#<R># x", "cfg['token'] = r#<R># x"),
            // A name behind it keeps its own value hidden.
            ("cfg['token'] = <R>:API key: FAKE2345", "cfg['token'] = <R>:API key: <R>"),
            ("cfg['token'] = <R>:token: str = FAKE2345", "cfg['token'] = <R>:token: str = <R>"),
        ] {
            let with_marker = |text: &str| text.replace("<R>", SECRET_MARKER);
            assert_eq!(clean(&with_marker(text)).0, with_marker(expected), "{text}");
        }
    }

    #[test]
    fn a_name_without_a_value_does_not_split_the_value_it_is_in() {
        check(&[
            ("**Password:** Xsecret=1", "**Password:** [REDACTED:secret]", 1),
            ("**Password:** S3cretPassword:1 (old)", "**Password:** [REDACTED:secret] (old)", 1),
            ("password: str = FAKE0123token:ab", "password: str = [REDACTED:secret]", 1),
        ]);
    }

    #[test]
    fn a_pair_encoded_for_a_url_ends_at_an_encoded_line_break() {
        check_keys(&[
            (r"KEY%3Afake_value_0123\nls two", r"KEY%3A[REDACTED:secret]\nls two", 2),
            (r"KEY%3Afake_value_0123\\nls two", r"KEY%3A[REDACTED:secret]\\nls two", 2),
            (r"KEY%3Afake_value_0123\u000als two", r"KEY%3A[REDACTED:secret]\u000als two", 2),
            (r"KEY%3A443\nls two", r"KEY%3A443\nls two", 1),
        ]);
    }

    #[test]
    fn numbers_booleans_types_and_positions_are_kept() {
        for text in [
            "--> src/token.rs:12:5\n",
            "src/access_token.ts:1234:56: error TS1005",
            "at parse (Token.java:125)",
            "src/token.py:1234: warning",
            "let token_count = 12345;",
            "f(max_tokens=4096)",
            "maxTokens: 16_384,",
            "{ passwordMinLength: 1234.5 }",
            "token_expires_in=86400",
            "tokenExpiresAt: 1735689600000",
            "automountServiceAccountToken: false",
            "if self.has_password == true",
            "require-password = true",
            "passwordRequired: true,",
            "struct A { token: &'static str, name: &'static str }",
            "token: &'static str,",
            "token: Option<&'static str>, name: &'static str",
            "fn f(token: &str) -> bool {",
            "password: Option<String>,",
            "password: string;",
            "key_token: [u8; 32]",
            "def f(token: str, tokens: List[str]) -> bool:",
            "**max_tokens:** 4096",
            "let token_count: usize = 12345;",
            "has_token: bool = false",
            r#"{"at": "src/token.rs:12:5"}"#,
            "token: &'static str, secret: &'static str, name: &'static str",
            "[REDACTED:keep-a] [REDACTED:keep-cc] [REDACTED:keep-",
        ] {
            assert_eq!(clean(text), (text.into(), 0), "{text}");
        }
        assert_eq!(
            clean(r#"const TOKEN: &'static str = "FAKE VALUE";"#),
            ("const TOKEN: &'static str = [REDACTED:secret];".into(), 1)
        );
    }

    /// The name and the value decide together: neither is enough alone.
    #[test]
    fn a_value_that_can_be_a_secret_is_replaced_whatever_it_looks_like() {
        const NAMES: [&str; 19] = [
            "password", "token", "tokens", "API_KEY", "db.password", "pin_token", "otp-secret", "reset_token_id", "secretName",
            "tokenaccount", "token_account", "count_password", "limit.token", "passwordHash", "has.token", "isolated_token",
            "issuer_token", "token.txt", "secret.env",
        ];
        const VALUES: [&str; 13] = [
            "4711", "123456", "12345678", "1234.5", "12_345", "0123456789012345678901", "deadbeef01", "true", "false", "hunter2",
            "12:34", "String", "string",
        ];
        // Of a kind that is kept, but not of the kind that goes with the value.
        const MIXED: [(&str, &[&str]); 5] = [
            ("token_count", &["12345678901234", "0x12345678", "12345abc", "true", "12:34", "12345\\ FAKE", "12345\"FAKE\"", "1.2.3.4"]),
            ("has_password", &["1234", "12345678", "truely", "hunter2", "true\"FAKE\"", "12:34"]),
            ("token.rs", &["1234", "hunter2", "123456:7", "12:hunter2", "1:2:3", "true"]),
            ("token", &["Token", "&'static", "FAKE<String>", "&hunter2", "Option<hunter2>"]),
            ("token_limiter", &["12345"]),
        ];
        let rows = NAMES.iter().map(|name| (*name, VALUES.as_slice())).chain(MIXED);
        for (name, values) in rows {
            for (separator, value) in ["=", ":", " = ", ": ", ":\n  "].iter().flat_map(|s| values.iter().map(move |v| (s, v))) {
                // A lifetime is a type only after a colon.
                if *value == "&'static" && separator.contains(':') {
                    continue;
                }
                for end in ["", " x", "\n", ",", ";"] {
                    // With one of these behind it, the name of a type is one.
                    if value.eq_ignore_ascii_case("string") && separator.contains(':') && !end.trim().is_empty() && end != " x" {
                        continue;
                    }
                    let text = format!("{name}{separator}{value}{end}");
                    let (out, hits) = clean(&text);
                    assert!(hits == 1 && !out.contains(value), "{text} -> {out}");
                }
            }
        }
        for text in [
            r#"token: &'static str = concat!("FAKE", 'x')"#,
            "token: &'static str, /* FAKE2 */ name: &'static str",
            "token: &'static str 'FAKE'",
            "token=&'static FAKE' x",
            "token: &'static str, FAKE, name: &'static str",
            "token: &'static str, password: FAKE, name: &'static str",
            "$config['password'] = FAKE2abc;tokens:string[]",
            "API key: FAKE12345,tokens:string[]",
            "password=FAKE,token_count:12345,FAKE",
        ] {
            assert!(!clean(text).0.contains("FAKE"), "{text} -> {}", clean(text).0);
        }
        // A name of a parameter stands between two lifetimes, after a comma and a blank.
        for text in [
            "API_KEY: |\n  &'static:correcthorse:",
            "passwordRequired:\n  &'static;sk:correcthorse:",
            "token: &'static str, correcthorse:'",
            "token: &'static str;correcthorse: &'static str",
            "token: >\n  Option<String>correcthorse;",
        ] {
            assert!(!clean(text).0.contains("correcthorse"), "{text} -> {}", clean(text).0);
        }
        // Without a line break it opens no block.
        check(&[("password=>2345", "password=[REDACTED:secret]", 1)]);
        // Nor with one that was typed, since the text is not redacted in another form.
        check(&[(r#"token: \r\n = "FAKE1 x""#, "token: [REDACTED:secret] = [REDACTED:secret]", 2)]);
        // A block of YAML is text, whatever it looks like.
        for block in ["|\n  string;", ">\n  Option<String>"] {
            assert_eq!(clean(&format!("token: {block}")).1, 1, "{block}");
        }
        // Not between two lifetimes, so the `'` can be a quote.
        for (text, rest) in [
            ("token: &'static str, name: 'static x", " x"),
            ("token: &'static str, name: &'stat x", " x"),
            ("token: &'static str, name: &'staticx", ""),
            ("token: &'staticx: &'static", ""),
            ("token: &'static str, name: 'str y'", " y'"),
        ] {
            assert_eq!(clean(text), (format!("token: [REDACTED:secret]{rest}"), 1), "{text}");
        }
    }

    #[test]
    fn a_typed_code_marker_is_not_taken_for_one_of_ours() {
        check(&[
            (r#"password=[REDACTED:keep-aa]"FAKE VALUE" x"#, "password=[REDACTED:secret] x", 1),
            ("[REDACTED:keep-gigigigi] password=hunter2", "[REDACTED:kept-gigigigi] password=[REDACTED:secret]", 1),
        ]);
    }

    #[test]
    fn a_long_type_that_is_kept_does_not_hide_the_value_after_it() {
        for text in [
            r#"token: Map<string,Map<string,Map<string,Array<Array<string>>>>> = "FAKE VALUE""#,
            r#"token: Option<&'static str>, has_password: &'static [&'static str] = "FAKE VALUE""#,
        ] {
            let (out, _) = clean(text);
            assert_eq!(out, text.replace("\"FAKE VALUE\"", SECRET_MARKER));
        }
    }

    #[test]
    fn code_in_the_value_of_another_name_does_not_split_it() {
        check(&[
            ("**Password:** Xtoken_count=12345 (old)", "**Password:** [REDACTED:secret] (old)", 1),
            ("password: str = FAKE0123token_count:12345", "password: str = [REDACTED:secret]", 1),
            ("API key: FAKE0123token_count:12345 x", "API key: [REDACTED:secret] x", 1),
            (r"API key: FAKE0123\ntoken_count:12345 x", r"API key: [REDACTED:secret]\ntoken_count:12345 x", 1),
        ]);
    }

    #[test]
    fn a_new_kind_of_name_hides_no_less_than_the_names_in_its_value() {
        for text in [
            r"API key: password=abcd1234\ FAKETAIL x",
            r#"cfg['token'] = password=abcd1234"FAKE TAIL" x"#,
            "API key: 'aaaa1111, export TOKEN := 'FAKE2222';",
            r#"cfg["token"]='aaaa1111; password => 'FAKE2222';"#,
            r#"setenv('token',"password="FAKE2x"#,
            r#"API key: FAKE1234,secret=FAKE_VALUE_0123"#,
        ] {
            assert!(!clean(text).0.contains("FAKE"), "{text} -> {}", clean(text).0);
        }
    }

    #[test]
    fn an_address_after_a_spaced_name_is_kept_without_its_secrets() {
        check(&[
            ("API key: https://platform.example.com/keys/v2", "API key: https://platform.example.com/keys/v2", 0),
            ("access key: arn:aws:iam::123456789012:user/x", "access key: arn:aws:iam::123456789012:user/x", 0),
            ("API key: https://bob:FAKE_0123@host/v2 x", "API key: [REDACTED:secret] x", 1),
            ("API key: https://host/v2?token=FAKE_0123 x", "API key: https://host/v2?token=[REDACTED:secret] x", 1),
        ]);
    }

    /// `<S>` in the output of a row stands for the marker.
    fn check_forms(rows: &[(&str, &str)]) {
        for (text, expected) in rows {
            check(&[(text, &expected.replace("<S>", SECRET_MARKER), expected.matches("<S>").count())]);
        }
    }

    fn check_kept(texts: &[&str]) {
        for text in texts {
            assert_eq!(clean(text), ((*text).into(), 0), "{text}");
        }
    }

    #[test]
    fn a_password_in_a_url_is_covered() {
        for (before, long) in [("", "fake".repeat(64)), ("ey", "JFAKE-fake_".repeat(80)), ("", "FAKE/".repeat(200))] {
            let (out, hits) = clean(&format!("x https://user:{before}{long}@h.example/ y"));
            assert_eq!((out.replace(LONG_MARKER, SECRET_MARKER), hits), (format!("x https://user:{SECRET_MARKER}@h.example/ y"), 1));
        }
        check_forms(&[
            ("git clone https://bob:FAKEPASS@host/x.git y", "git clone https://bob:<S>@host/x.git y"),
            ("DATABASE_URL=\"postgres://app:FAKE1234@db:5432/app\"", "DATABASE_URL=\"postgres://app:<S>@db:5432/app\""),
            ("redis://:FAKE1234@cache:6379/0", "redis://:<S>@cache:6379/0"),
            // Up to the last `@`, also behind characters that should be encoded.
            ("https://bob:FAKE@é:1234@host:443/p?a=b@c", "https://bob:<S>@host:443/p?a=b@c"),
            ("mysql://u:FAKE/12#34?5@db/x", "mysql://u:<S>@db/x"),
            ("mongodb://u:FAKE1234@h1:27017,h2:27017/x", "mongodb://u:<S>@h1:27017,h2:27017/x"),
            ("http://a:FAKE1@h http://b:FAKE2@h", "http://a:<S>@h http://b:<S>@h"),
            ("(https://bob:1234@host)", "(https://bob:<S>@host)"),
        ]);
        check_kept(&[
            "https://host:8080/",
            "https://host:8080/@scope/pkg@1.2.3",
            "http://[::1]:8080/a@b",
            "https://host/a:bcde@f",
            "https://host/?next=a:bcde@f",
            "https://bob@host:8443/x",
            "ssh://git@github.com:22/a/b.git",
            "git@github.com:org/repo.git",
            "npm i pkg@npm:other@1.2.3",
            "https://bob:@host/",
            "https://bob:abc@host/",
            "https://bob:$DB_PASS@host/",
            "https://bob:${DB_PASS}@host/",
            "postgres://{user}:{password}@{host}/{db}",
            "https://<user>:<password>@host/",
            "https://bob:****@host/",
            // No `@` behind a long word.
            &format!("https://host:{}", "a".repeat(600)),
            "f\"{scheme}://{a}:{b}@{c}\"",
            "http://localhost:3000 and bob@example.com",
        ]);
    }

    #[test]
    fn basic_credentials_and_cookies_are_covered() {
        check_forms(&[
            // `FAKE_USER:FAKE_PASS`
            (concat!("curl -H 'Authorization: Basic ", "RkFLRV9VU0VSOkZBS0VfUEFTUw==' x"), "curl -H 'Authorization: Basic <S>' x"),
            (concat!("> proxy-authorization: basic ", "RkFLRV9VU0VSOkZBS0VfUEFTUw==\r\nx"), "> proxy-authorization: basic <S>\r\nx"),
            (concat!(r#"{"Authorization": "Basic "#, r#"RkFLRV9VU0VSOkZBS0VfUEFTUw=="}"#), r#"{"Authorization": "Basic <S>"}"#),
            (concat!(r#"auth = "Basic "#, r#"RkFLRV9VU0VSOkZBS0VfUEFTUw==""#), r#"auth = "Basic <S>""#),
            // Cut, or not of this form: only behind the name of the header.
            ("Authorization: Basic FAKEfake1234", "Authorization: Basic <S>"),
            ("Cookie: sid=FAKE1234; theme=dark\nHost: x", "Cookie: sid=<S>\nHost: x"),
            ("curl -H 'cookie: sid=FAKE1234; b=\"x y\"' https://host/", "curl -H 'cookie: sid=<S>' https://host/"),
            (r#"{"Cookie": "sid=FAKE1234", "n": 1}"#, r#"{"Cookie": "sid=<S>", "n": 1}"#),
            (r#"-d "{\"Cookie\": \"sid=FAKE1234\"}""#, r#"-d "{\"Cookie\": \"sid=<S>\"}""#),
            ("< Set-Cookie: sid=FAKE1234; Path=/; HttpOnly", "< Set-Cookie: sid=<S>; Path=/; HttpOnly"),
            ("set-cookie: sid=FAKE1234\r\nserver: x", "set-cookie: sid=<S>\r\nserver: x"),
        ]);
        let (out, _) = clean("Cookie: a_token=FAKE1; sid=FAKE2; b=FAKE3");
        assert!(!out.contains("FAKE"), "{out}");
        check_kept(&[
            "Authorization: Basic auth is required",
            "Authorization: Basic authentication",
            "Basic information: see below",
            "Basic Usage1234567",
            "WWW-Authenticate: Basic realm=\"site 1234\"",
            "Authorization: Basic $CREDENTIALS",
            "BasicBlock bb12345678",
            "cookie: true",
            "cookie: string;",
            "Cookie: a small file that a site stores",
            "cookies: [a=bcde]",
            "document.cookie = \"lang=english\"",
            "Set-Cookie: a=; Max-Age=0",
            "cookie: a == bcde",
        ]);
    }

    #[test]
    fn tokens_with_the_prefix_of_a_vendor_are_covered() {
        // In parts, so that no scanner takes them for real ones.
        let tokens = [
            concat!("sk", "-FAKEfake0123FAKEfake0123"),
            concat!("sk", "-proj-FAKE_fake0123-FAKEfake0123"),
            concat!("sk", "-ant-api03-FAKEfake0123FAKEfake"),
            concat!("sk", "-0123456789abcdef0123456789abcdef"),
            concat!("sk", "_live_FAKEfake0123FAKEfake"),
            concat!("rk", "_test_FAKEfake0123FAKEfake"),
            concat!("xo", "xb-0123456789-FAKEfake0123"),
            concat!("xo", "xp-0123456789-FAKEfake0123"),
            concat!("gl", "pat-FAKEfake0123FAKE_fake"),
            concat!("gl", "pat-FAKEfake0123FAKEfake.01.0a1b2c3d4"),
            concat!("npm", "_FAKEfake0123FAKEfake0123FAKEfake0123"),
            concat!("py", "pi-AgEIFAKEfake0123FAKE-fake_0123"),
            concat!("AI", "zaFAKEfake0123FAKE-fake0123FAKEfake012"),
            concat!("hv", "s.FAKEfake0123FAKEfake0123"),
            concat!("ey", "JhbGciOiJub25lIn0.", "ey", "JzdWIiOiJGQUtFIn0.FAKE_fake-0123"),
            // Without a signature.
            concat!("ey", "JhbGciOiJub25lIn0.", "ey", "JzdWIiOiJGQUtFIn0."),
        ];
        for token in tokens {
            for (text, expected) in [
                ("T", "<S>"),
                ("x T, y", "x <S>, y"),
                ("login --with 'T'", "login --with '<S>'"),
                ("{\"a\":\"T\"}", "{\"a\":\"<S>\"}"),
                ("https://T@host/", "https://<S>@host/"),
                ("éTé", "é<S>é"),
            ] {
                let (out, hits) = clean(&text.replace('T', token));
                // The dot behind a token can be the end of a sentence.
                let expected = if token.ends_with('.') { expected.replace("<S>", "<S>.") } else { expected.into() };
                assert_eq!((out.clone(), hits), (expected.replace("<S>", SECRET_MARKER), 1), "{text} {token}");
                assert_eq!(clean(&out), (out, 0));
            }
        }
        check_kept(&[
            "task-0123456789abcdef0123456789",
            "risk-Assessment-2024-Report-Final",
            "sk-learn",
            "sk-learn-compatible-estimators-2",
            "class=\"sk-toggleable__content-fitted-2\"",
            "sk_live_",
            "sk_live_...",
            "xoxb-your-token",
            "npm_config_registry npm_package_dependencies_react_version_18",
            "pypi-attestations-for-publishing-2",
            "AIzawa",
            "hvs.length",
            concat!("gl", "pat-xxxxxxxxxxxxxxxxxxxx"),
            "eyJhbGciOi...",
            "eyJ.a.b",
        ]);
    }

    #[test]
    fn values_of_names_that_end_in_pass_or_key_are_covered() {
        check_forms(&[
            ("DB_PASS=FAKEhorse", "DB_PASS=<S>"),
            ("export DB_PASS='FAKE one' x", "export DB_PASS='<S>' x"),
            ("DB_PASS: 4711", "DB_PASS: <S>"),
            ("docker run -e MYSQL_PASS=FAKEhorse mysql", "docker run -e MYSQL_PASS=<S> mysql"),
            ("$db_pass = 'FAKEhorse';", "$db_pass = '<S>';"),
            (r#"{"dbPass": "FAKEhorse"}"#, r#"{"dbPass": "<S>"}"#),
            (r#"-d "{\"dbPass\": \"FAKEhorse\"}""#, r#"-d "{\"dbPass\": \"<S>\"}""#),
            ("smtp.pass = FAKE1234", "smtp.pass = <S>"),
            ("let db_pass: &str = \"FAKEhorse\";", "let db_pass: &str = \"<S>\";"),
            ("define('DB_PASS', 'FAKEhorse');", "define('DB_PASS', '<S>');"),
            ("os.environ[\"DB_PASS\"] = \"FAKEhorse\"", "os.environ[\"DB_PASS\"] = \"<S>\""),
            ("STRIPE_KEY=FAKE1234abcd", "STRIPE_KEY=<S>"),
            ("ENCRYPTION_KEY: \"FAKE+1234/abcd==\"", "ENCRYPTION_KEY: \"<S>\""),
            // Base64 can start with a `/`.
            ("ENCRYPTION_KEY: \"/FAKE1234abcd==\"", "ENCRYPTION_KEY: \"<S>\""),
            ("private_key = 'FAKE1234abcd'", "private_key = '<S>'"),
            (r#"{"encryptionKey": "FAKE1234abcd"}"#, r#"{"encryptionKey": "<S>"}"#),
            ("signing-key: FAKE1234abcd # x", "signing-key: <S> # x"),
            ("SIGNING_KEY=FAKE-horse-42", "SIGNING_KEY=<S>"),
            ("x;AccountKey=FAKE1234abcd==", "x;AccountKey=<S>"),
        ]);
        check_kept(&[
            "PASS: test_parse_1234",
            "pass=true 1234abcd",
            "bypass: abcd1234",
            "compass = 'north 1'",
            "let render_pass = encoder.begin_render_pass(&desc1234);",
            "first_pass = \"some text\"",
            "renderPass: 'main1234'",
            "TEST_PASS: 1234 of 1250",
            "db_pass: str",
            "DB_PASS: string;",
            "db_pass = load(path1234)",
            "DB_PASS=$OTHER_PASS",
            "DB_PASS=${OTHER_PASS}",
            "DB_PASS=$(cat file1234)",
            "DB_PASS = os.getenv(\"NAME_12345\")",
            "connect(db_pass=self.db_pass, 1)",
            "type SigningKey = ecdsa::SigningKey<NistP256>;",
            "f(private_key: pkcs8::KeyInfo1<'_>)",
            "sha2_pass: &Output<Sha512>, b",
            "generate_private_key: x25519_generate_private_key,",
            "DB_PASS=<your password>",
            "DB_PASS=abc",
            "DB_PASS=",
            "DB_PASS:\n  - some_text",
            "if db_pass == other1234 {",
            "f(\"Enter DB_PASS:\"); g(\"some text\")",
            "https://host/?a=b&key=abcd1234efgh",
            "keyboard: qwerty12345",
            "monkey_key = abcd1234",
            "primary_key: id",
            "PRIMARY_KEY=user_id_1234",
            "SSH_PUBLIC_KEY=\"abcd1234efgh\"",
            "CACHE_KEY=linux-node-18-abc",
            "key: abcd1234",
            "SORT_KEY=created_at",
            "const STORAGE_KEY = 'app-settings-v2';",
            "HOT_KEY=ctrl+alt+f12",
            "session_key = \"user_12345\"",
            "SIGNING_KEY=/etc/keys/site1234.pem",
            "const SIGNING_KEY: &str = load();",
            "private_key: Option<[u8; 32]>,",
            "event.KEY=abcd1234",
        ]);
    }

    #[test]
    fn values_of_names_that_end_in_pwd_are_covered() {
        check_forms(&[
            ("MYSQL_PWD=FAKEhorse mysql -u root", "MYSQL_PWD=<S> mysql -u root"),
            ("export MYSQL_PWD='FAKE one' x", "export MYSQL_PWD='<S>' x"),
            ("docker run -e MYSQL_PWD=FAKEhorse mysql", "docker run -e MYSQL_PWD=<S> mysql"),
            ("DB_PWD: 4711", "DB_PWD: <S>"),
            ("TEST_PWD=FAKEhorse", "TEST_PWD=<S>"),
            ("MYSQL_PWD=FAKE/horse", "MYSQL_PWD=<S>"),
            ("MYSQL_PWD='$fake/horse'", "MYSQL_PWD='<S>'"),
            ("MYSQL_PWD=é\u{1f511}é\u{1f511}\nls", "MYSQL_PWD=<S>\nls"),
            ("$db_pwd = 'FAKEhorse';", "$db_pwd = '<S>';"),
            ("dbPwd=FAKE1234", "dbPwd=<S>"),
            (r#"{"dbPwd": "FAKEhorse"}"#, r#"{"dbPwd": "<S>"}"#),
            ("- name: MYSQL_PWD\n  value: FAKEhorse", "- name: MYSQL_PWD\n  value: <S>"),
            ("INIT_PWD=/Users/me/app DB_PWD=FAKEhorse", "INIT_PWD=/Users/me/app DB_PWD=<S>"),
        ]);
        check_kept(&[
            "PWD=/Users/me/app",
            "PWD=FAKEhorse",
            "OLDPWD=/Users/me/app",
            "OLDPWD=FAKEhorse",
            "pwd: FAKE1234",
            "INIT_CWD=/Users/me/app",
            "INIT_CWD=some_dir",
            "INIT_PWD=/Users/me/app",
            "INIT_PWD=\"/Users/me/my app\"",
            // One part with a digit looks like base64, which can start with a `/`.
            "INIT_PWD=/workspace1",
            "initPwd = '/workspace1'",
            "BUILD_PWD=~/src",
            "BUILD_PWD=./src",
            "BUILD_PWD=../src",
            "BUILD_PWD=$HOME/src",
            "BUILD_PWD=\"${HOME}/src\"",
            "OLD_PWD=$PWD",
            "OLD_PWD=$(pwd)",
            "OLD_PWD=`pwd`",
            "old_pwd=\"$(pwd)\"",
            "- name: INIT_PWD\n  value: /workspace1",
            "MYSQL_PWD=$PASS",
            "MYSQL_PWD=${X}",
            "MYSQL_PWD=<password>",
            "MYSQL_PWD=<your password>",
            "MYSQL_PWD=abc",
            "MYSQL_PWD=",
            "db_pwd=horse",
            "db_pwd: str",
        ]);
    }

    /// The rule for these names runs last, so what stands behind or in their value is still found.
    #[test]
    fn a_name_that_ends_in_pwd_does_not_hide_what_follows_from_the_other_rules() {
        check_forms(&[
            ("MYSQL_PWD= mysql -u root -pFAKEhorse db", "MYSQL_PWD= mysql -u root -p<S> db"),
            ("MYSQL_PWD=\tmysqldump -u root -pFAKEhorse db", "MYSQL_PWD=\tmysqldump -u root -p<S> db"),
            ("MYSQL_PWD= curl -u bob:FAKEhorse h", "MYSQL_PWD= curl -u bob:<S> h"),
            ("MYSQL_PWD= sshpass -p FAKEhorse ssh h", "MYSQL_PWD= sshpass -p <S> ssh h"),
            ("MYSQL_PWD= wget --password FAKEhorse h", "MYSQL_PWD= wget --password <S> h"),
            ("MYSQL_PWD=;mysql -u root -pFAKEhorse db", "MYSQL_PWD=<S> -u root -p<S> db"),
            ("MYSQL_PWD=;DB_PASS=FAKEhorse db", "MYSQL_PWD=;DB_PASS=<S> db"),
            ("MYSQL_PWD=FAKEmule mysql -u root -pFAKEhorse db", "MYSQL_PWD=<S> mysql -u root -p<S> db"),
            // The word goes as a whole, since a password in `.env` can hold these characters.
            ("MYSQL_PWD=FAKEmule;mysql -u root -pFAKEhorse db", "MYSQL_PWD=<S> -u root -p<S> db"),
            ("MYSQL_PWD=FAKEmule&&curl -u bob:FAKEhorse h", "MYSQL_PWD=<S> -u bob:<S> h"),
            ("MYSQL_PWD=FAKE&mule;x,y|z ls", "MYSQL_PWD=<S> ls"),
            ("db_pwd=FA1&KEmule ls", "db_pwd=<S> ls"),
            ("db_pwd=FAKE1234;f(x)", "db_pwd=<S>;f(x)"),
            ("DB_PWD=FAKEhorse;f(x) ls", "DB_PWD=<S> ls"),
            ("DB_PWD = FAKEhorse", "DB_PWD = <S>"),
            // The value is kept, and the word is read on.
            ("INIT_PWD=/app;DB_PASS=FAKEhorse", "INIT_PWD=/app;DB_PASS=<S>"),
            ("OLD_PWD=`pwd`;DB_PASS=FAKEhorse", "OLD_PWD=`pwd`;DB_PASS=<S>"),
            ("OLD_PWD=$(pwd);DB_PASS=FAKEhorse", "OLD_PWD=$(pwd);DB_PASS=<S>"),
            ("{INIT_PWD:/app,DB_PASS:FAKEhorse}", "{INIT_PWD:/app,DB_PASS:<S>"),
            ("?INIT_PWD=/app&DB_PASS=FAKEhorse", "?INIT_PWD=/app&DB_PASS=<S>"),
            ("INIT_PWD=/app;DB_PWD=FAKEhorse", "INIT_PWD=/app;DB_PWD=<S>"),
            ("BUILD_PWD=./src;DB_PWD=FAKEhorse", "BUILD_PWD=./src;DB_PWD=<S>"),
            ("BUILD_PWD=../src;DB_PWD=FAKEhorse", "BUILD_PWD=../src;DB_PWD=<S>"),
            ("OLD_PWD=$PWD&&DB_PWD=FAKEhorse", "OLD_PWD=$PWD&&DB_PWD=<S>"),
            ("INIT_PWD=/app|DB_PWD=FAKEhorse", "INIT_PWD=/app|DB_PWD=<S>"),
            ("db_pwd=mule;DB_PWD=FAKEhorse", "db_pwd=mule;DB_PWD=<S>"),
            // What another rule has replaced stays as it is.
            ("MYSQL_PWD=FAKEmule;DB_PASS=FAKEhorse ls", "MYSQL_PWD=<S>;DB_PASS=<S> ls"),
            ("db_pwd=FAKE1234;DB_PASS=FAKEhorse ls", "db_pwd=<S>;DB_PASS=<S> ls"),
            ("- name: MYSQL_PWD\n  value: FAKEmule; DB_PASS=FAKEhorse", "- name: MYSQL_PWD\n  value: <S>; DB_PASS=<S>"),
            ("{DB_PWD:FAKEmule,DB_PASS:[REDACTED:secret]}", "{DB_PWD:<S>,DB_PASS:[REDACTED:secret]}"),
            ("f(DB_PWD=FAKEmule,DB_PASS=[REDACTED:secret])", "f(DB_PWD=<S>,DB_PASS=[REDACTED:secret])"),
            (concat!("MYSQL_PWD=sk", "-FAKEfake0123FAKEfake0123;ls"), "MYSQL_PWD=<S>;ls"),
        ]);
        check_kept(&["MYSQL_PWD= mysql -u root", "MYSQL_PWD=; mysql -u root", "DB_PWD=load(a,b)", "DB_PWD: Map<abc,def>", "db_pwd=self1234.db_pwd", "DB_PWD=null", "db_pwd=null,b"]);
    }

    #[test]
    fn a_password_can_start_with_what_joins_two_commands() {
        check_forms(&[
            ("DB_PWD=&FAKEhorse42", "DB_PWD=<S>"),
            ("DB_PWD=,FAKEhorse42", "DB_PWD=<S>"),
            ("DB_PWD: ,FAKEhorse42", "DB_PWD: <S>"),
            ("MYSQL_PWD=;FAKEhorse42 mysql", "MYSQL_PWD=<S> mysql"),
            ("DB_PWD=FAKE4(&horse42", "DB_PWD=<S>"),
            ("DB_PWD=x&FAKEhorse42", "DB_PWD=<S>"),
            ("DB_PWD=null&FAKEhorse42", "DB_PWD=<S>"),
            ("db_pwd=x&FAKEhorse42", "db_pwd=<S>"),
            ("DB_PWD=$fake&horse42", "DB_PWD=<S>"),
            // A marker is only the value of another name if it ends the word behind such a name.
            ("DB_PWD=x;STRIPE_KEY=[REDACTED:secret]FAKEhorse42", "DB_PWD=<S>"),
            ("DB_PWD=FAKE;horse=[REDACTED:secret]", "DB_PWD=<S>"),
            ("DB_PWD=x/DB_PASS=[REDACTED:secret]", "DB_PWD=<S>"),
        ]);
    }

    /// What starts like a path or a variable, or in backticks, is no part of this: it can be a
    /// directory.
    #[test]
    fn a_name_in_pwd_hides_all_that_the_same_name_in_pass_hides() {
        const VALUES: u64 = 5_000;
        const MAX_PARTS: usize = 5;
        let parts = [
            "FAKE", "FAKE", "&", "&", ";", ",", "|", "x", "null", "true", "none", "*", "(", ")", "<", ">", "{", "}", "[", "]", "@", ":", "::", "=", "!", "#", "-", "é", "\u{1f511}",
            "http://", "/", "$", ".", "\\", "\\n", "B=", "string", "[REDACTED:secret]",
        ];
        let mut rng = crate::test_rng::Rng::new(0x9e37_79b9_7f4a_7c15);
        for _ in 0..crate::test_rng::rounds(VALUES) {
            let mut value = String::new();
            for number in 0..1 + rng.below(MAX_PARTS) {
                let part = *rng.pick(&parts);
                value.push_str(part);
                if part == "FAKE" {
                    value.push_str(&format!("horse{number}"));
                }
            }
            // `=>` and `:=` are separators, too.
            let start = value.trim_start_matches(['=', '>', ':']);
            // A value can start behind one character, as in `&[...]`, and a marker there is kept.
            let is_marked = start.get(1..).is_some_and(|rest| rest.starts_with("[REDACTED:"));
            if is_marked || start.starts_with(['$', '/', '`', '[']) || start.starts_with("./") {
                continue;
            }
            for (pwd, pass) in [("DB_PWD=", "DB_PASS="), ("DB_PWD: ", "DB_PASS: "), ("db_pwd=", "db_pass="), ("- name: DB_PWD\n  value: ", "- name: DB_PASS\n  value: ")] {
                let (new, known) = (clean(&format!("{pwd}{value} ls")).0, clean(&format!("{pass}{value} ls")).0);
                for number in 0..MAX_PARTS {
                    let secret = format!("FAKEhorse{number}");
                    assert!(!new.contains(&secret) || known.contains(&secret), "{pwd}{value}\n{new}\n{known}");
                }
            }
        }
    }

    /// The word of a name that is not in capitals is read up to a limit, which can lie inside a
    /// character.
    #[test]
    fn a_character_across_the_limit_of_a_long_word_never_panics() {
        for name in ["db_pwd=", "dbPwd: ", "DB_PWD=", "- name: db_pwd\n  value: "] {
            for long in ["é", "数", "\u{1f511}"] {
                for offset in 120..=136 {
                    for behind in ["", ";", ";b=c", "[REDACTED:secret]", ";B=[REDACTED:secret]", " b", "\"", "\n"] {
                        for repeats in [1, 50] {
                            let start = format!("FAKE1234{}", "b".repeat(offset - 8));
                            let text = format!("{name}{start}{}{behind}", long.repeat(repeats));
                            let (once, hits) = clean(&text);
                            // As behind `db_pass`, a marker joined to a long word that is not in capitals.
                            let is_known = behind.starts_with('[') && offset + long.len() * repeats >= 128 && !name.contains("DB");
                            assert!(is_known || hits > 0 && !once.contains("FAKE1234"), "{text}\n{once}");
                            // The same with no value that is hidden, from the first character on.
                            let text = format!("{name}{}{}{behind}", "b".repeat(offset % 4), long.repeat(repeats + offset / long.len()));
                            clean(&text);
                        }
                    }
                }
            }
        }
    }

    /// `redact` as it was before the rule for `wget` and the one for names that end in `pwd`.
    fn clean_without_new_rules(text: &str) -> String {
        let (out, _) = redact_all_but_last_forms(text);
        let out = redact_forms(&out, &LAST_FORMS).map_or_else(|| out.to_string(), |(out, _)| out);
        redact_commands(&out, &COMMANDS[..2]).map_or(out, |(out, _)| out)
    }

    /// A name can end in `pwd` and hold a word such as `secret`. The earlier rule for `name:` and
    /// `value:` must read it as before, or the one for `mysql` misses the password behind it.
    #[test]
    fn a_secret_name_in_pwd_changes_nothing_for_the_earlier_rules() {
        let text = "- name: SECRET_PWD, value: $(pwd)- name: SECRET_PWD\n  value: \"a mysql -p'b \"FAKEhorse' x";
        assert!(!clean_without_new_rules(text).contains("horse"), "{}", clean_without_new_rules(text));
        assert!(!clean(text).0.contains("horse"), "{}", clean(text).0);
    }

    /// Whatever the value of the name is, no secret behind it is shown.
    #[test]
    fn the_rules_for_pwd_and_wget_only_add() {
        const SECRET: &str = "FAKEhorse42zebra";
        let token = concat!("sk", "-FAKEfake0123FAKEfake0123");
        let followers = [
            format!("mysql -u root -p{SECRET} db"),
            format!("curl -u bob:{SECRET} h"),
            format!("sshpass -p {SECRET} ssh h"),
            format!("wget --password {SECRET} h"),
            format!("DB_PASS={SECRET}"),
            format!("DB_PASSWORD={SECRET}"),
            format!("DB_PWD={SECRET}"),
            format!("STRIPE_KEY={SECRET}"),
            format!("{token} x"),
        ];
        let values = ["", "/app", "~/src", "/workspace1", "$PWD", "$HOME/a", "${X}", "`pwd`", "$(pwd)", "FAKEmule", "FAKE1234", "abc", "true", "f(a", "<password>", "'/a b'", "\"FAKE mule\"", "'cut"];
        for name in ["MYSQL_PWD=", "db_pwd=", "dbPwd: ", "\"DB_PWD\": ", "- name: A_PWD\n  value: ", "PWD=", "wget --password ", "wget --password="] {
            for value in values {
                for separator in [" ", ";", "&&", "|", ",", "\n", "; ", " && "] {
                    for follower in &followers {
                        let text = format!("{name}{value}{separator}{follower}");
                        let (new, old) = (clean(&text).0, clean_without_new_rules(&text));
                        for secret in [SECRET, token] {
                            assert!(!new.contains(secret) || old.contains(secret), "{text}\nold {old}\nnew {new}");
                            // The rule for `password=` takes the program too, behind a blank or a line break and
                            // also behind `;`, `&&`, `|` and `,`.
                            let is_known = name == "wget --password=";
                            assert!(is_known || !new.contains(secret), "{text}\n{new}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_value_beside_a_secret_name_is_covered() {
        check_forms(&[
            (
                "env:\n- name: DB_PASSWORD\n  value: FAKE1234\n- name: MODE\n  value: some text",
                "env:\n- name: DB_PASSWORD\n  value: <S>\n- name: MODE\n  value: some text",
            ),
            ("- name: \"API_TOKEN\"\r\n  value: \"FAKE one\" # x\r\n", "- name: \"API_TOKEN\"\r\n  value: \"<S>\" # x\r\n"),
            ("- name: DB_PASS\n  value: FAKE one # x", "- name: DB_PASS\n  value: <S> # x"),
            ("- name: DB_PASSWORD # db\n  value: FAKEhorse", "- name: DB_PASSWORD # db\n  value: <S>"),
            ("- name: DB_PASSWORD # DB_PASS=FAKEhorse", "- name: DB_PASSWORD # DB_PASS=<S>"),
            ("- name: DB_PASSWORD # DB_PASS=FAKE1\n  value: FAKE2", "- name: DB_PASSWORD # DB_PASS=<S>\n  value: <S>"),
            ("- name: \"DB_PASSWORD\"  #\r\n  value: 'FAKE one'", "- name: \"DB_PASSWORD\"  #\r\n  value: '<S>'"),
            ("- name: db_pass\n  value: FAKEhorse", "- name: db_pass\n  value: <S>"),
            ("- name: STRIPE_KEY\n  value: FAKE1234abcd", "- name: STRIPE_KEY\n  value: <S>"),
            ("- {name: API_TOKEN, value: FAKE1234}", "- {name: API_TOKEN, value: <S>}"),
            (r#"{"name": "API_TOKEN", "value": "FAKE1234"}"#, r#"{"name": "API_TOKEN", "value": "<S>"}"#),
            (r#"-p "{\"name\":\"API_TOKEN\",\"value\":\"FAKE1234\"}""#, r#"-p "{\"name\":\"API_TOKEN\",\"value\":\"<S>\"}""#),
            ("{\n  \"Name\": \"API_TOKEN\",\n  \"Value\": \"FAKE1234\"\n}", "{\n  \"Name\": \"API_TOKEN\",\n  \"Value\": \"<S>\"\n}"),
        ]);
        check_kept(&[
            "- name: API_TOKEN\n  valueFrom:\n    secretKeyRef: x",
            "- name: MAX_TOKENS\n  value: \"4096\"",
            "- name: HAS_TOKEN\n  value: \"true\"",
            "- name: TOKEN_FILE\n  value: /run/token.txt",
            "- name: TOKEN_URL\n  value: https://host/oauth",
            "- name: API_TOKEN\n  value: $(OTHER)",
            "- name: API_TOKEN\n  value: \"{{ .Values.api }}\"",
            "- name: API_TOKEN\n  value: abc",
            "- name: SORT_KEY\n  value: created_at",
            "- name: SORT_KEY\n- name: x\n  value: abcd1234",
            "name: my-token value: some",
            "- name: MODE # token\n  value: abcd1234",
            "- name: API_TOKEN # value: abcd1234",
            "- name: MODE\n  value: abcd1234",
        ]);
    }

    /// The forms in which only a passphrase goes to the end of its line.
    #[test]
    fn a_passphrase_is_covered_to_the_end_of_its_line() {
        for (text, expected) in [
            ("GPG_PASSPHRASE=FAKE horse battery staple\nA=b", "GPG_PASSPHRASE=<S>\nA=b"),
            ("PASSPHRASE=FAKEhorse battery\r\nA=b", "PASSPHRASE=<S>\r\nA=b"),
            ("  export GPG_PASSPHRASE=FAKE #horse it's \"x\"", "  export GPG_PASSPHRASE=<S>"),
            ("declare -x PASSPHRASE=FAKE horse", "declare -x PASSPHRASE=<S>"),
            ("MY_PASSPHRASE=FAKE1 ./deploy.sh", "MY_PASSPHRASE=<S>"),
            ("ssh_passphrase: FAKE horse battery # x", "ssh_passphrase: <S> # x"),
            ("a:\n  - passphrase: FAKE horse battery\n    b: c", "a:\n  - passphrase: <S>\n    b: c"),
            ("GPG_PASSPHRASE=true, FAKE battery", "GPG_PASSPHRASE=<S>"),
            ("GPG_PASSPHRASE=<horse> FAKE", "GPG_PASSPHRASE=<S>"),
            (
                "secrets:\n  a: 1\n  signing_passphrase: FAKE horse battery staple\nb: c",
                "secrets:\n  a: 1\n  signing_passphrase: <S>\nb: c",
            ),
            ("secrets:\n  signing_passphrase: FAKE horse battery staple\nb: c", "secrets:\n  <S> <S>\nb: c"),
            ("secrets:\n  - passphrase: FAKE horse # x", "secrets:\n  - passphrase: <S> # x"),
            // One word, as after `password`.
            ("wpa_passphrase=FAKEhorse battery", "wpa_passphrase=<S> battery"),
            ("docker run -e PASSPHRASE=FAKEhorse img", "docker run -e PASSPHRASE=<S> img"),
            ("gpg --passphrase=FAKEhorse -d file", "gpg --passphrase=<S> -d file"),
            ("Enter passphrase: FAKEhorse battery", "Enter passphrase: <S> battery"),
            // A string ends itself.
            ("PASSPHRASE=\"FAKE horse\" ./run", "PASSPHRASE=<S> ./run"),
            ("passphrase: 'FAKE horse' x", "passphrase: <S> x"),
        ] {
            assert_eq!(clean(text).0, expected.replace("<S>", SECRET_MARKER), "{text}");
            check_second_pass(text);
        }
        assert_eq!(clean("PASSPHRASE=FAKE horse battery").1, 1);
        check_kept(&[
            "GPG_PASSPHRASE: ${{ secrets.GPG_PASSPHRASE }}",
            "passphrase: {{ .Values.passphrase }}",
            "passphrase: {{ vault_pass }} # x y",
            "if (passphrase == other) { return foo }",
            "if (passphrase === other) { return foo }",
            "if passphrase == confirm:",
            "passphrase_required: true # for all",
            "    passphrase: Option<String>, // from the user",
            "passphrase:",
            "Enter passphrase (empty for no passphrase): ",
            "Enter passphrase for key '/Users/x/id': ",
            "a passphrase is like a password",
        ]);
    }

    /// `passphrase` is a word like `password` for every rule, so what one form hides or keeps
    /// after the one name it does after the other.
    #[test]
    fn a_passphrase_is_treated_like_a_password() {
        // `true` when the value must go.
        let forms: [(&str, bool); 58] = [
            ("\"N\": \"hunter2horse", true),
            ("'N': 'hunter2horse", true),
            (r#"{\"N\": \"hunter2horse"#, true),
            ("N: Xk9(aB2!qRt", true),
            ("wpa_N=aB3xY9(zQ7wR2", true),
            ("N: aB3xY9[zQ7wR2", true),
            ("wpa_N=aB3xY9::zQ7wR2", true),
            ("--N=aB3xY9zQ7wR2[", true),
            ("N: #hunter2horse", true),
            ("GPG_N=/horsebattery", true),
            ("GPG_N=$ECRETHORSE", true),
            ("const N: &[u8] = b\"hunter2 horse\";", true),
            ("N = \"\"\"hunter\n2horse\"\"\"", true),
            ("Ns:\n  - hunter2horse", true),
            ("Ns:\n  a: hunter2horse", true),
            ("`N`: `hunter2 horse`", true),
            ("N:\n  hunter2horse", true),
            ("**N**: hunter2horse", true),
            ("**N:** hunter2horse", true),
            ("N: |\n  hunter2 horse", true),
            ("x 'N: |\n  hunter2 horse'", true),
            ("N: [\n  hunter2horse\n]", true),
            ("tokens: x, N: [ # a\n  \"hunter2 horse\"\n]", true),
            ("N=\\\nhunter2horse", true),
            ("N!: string = 'hunter2 horse';", true),
            ("N: str = (b\"hunter2 horse\")", true),
            ("cfg['N'] = 'hunter2 horse'", true),
            ("define('N', 'hunter2 horse')", true),
            ("N := \"hunter2 horse\"", true),
            (":N => 'hunter2 horse'", true),
            ("N=hunter2\\ horse", true),
            ("N=$(echo hunter2 horse)", true),
            ("N='it\\'s hunter2'", true),
            ("curl -d 'a=b&N=hunter2horse' https://host/", true),
            ("{secrets: {N:\"hunter2 horse\"}}", true),
            ("Bearer N=hunter2horse", true),
            ("- name: DB_N\n  value: hunter2 horse", true),
            ("N: 4711", true),
            ("secrets:\n  a: 1\n  N: hunter2horse", true),
            ("N = prompt_N()?;", true),
            ("if (N == other) { return foo }", false),
            ("if (N === other) { return foo }", false),
            ("if N == confirm:", false),
            ("GPG_N: ${{ secrets.GPG_N }}", false),
            ("N: {{ .Values.N }}", false),
            ("N: {{ vault_pass }}", false),
            ("\"N\": null", false),
            ("N: abc", false),
            ("N_required: true", false),
            ("N_length = 4096", false),
            ("fn f(N: &str, n: u32) {", false),
            ("pub N: Option<String>,", false),
            ("Enter N: ", false),
            ("read -p \"N: \" x", false),
            ("println!(\"The N: {}\", some_text);", false),
            ("src/N.rs:12:5", false),
            ("the N is long", false),
            ("N\n", false),
        ];
        for (form, is_hidden) in forms {
            for (password, passphrase) in [("password", "passphrase"), ("PASSWORD", "PASSPHRASE"), ("dbPassword", "dbPassphrase")] {
                let like_password = clean(&form.replace('N', password));
                let text = form.replace('N', passphrase);
                let (out, hits) = clean(&text);
                assert_eq!((out.replace(passphrase, password), hits), like_password, "{text}");
                if text.contains(".PASSPHRASE") || passphrase == "dbPassphrase" {
                    continue;
                }
                assert!(if is_hidden { hits > 0 && !out.contains("hunter2") } else { out == text }, "{text} -> {out}");
            }
        }
    }

    #[test]
    fn password_files_are_covered() {
        check_forms(&[
            ("machine host.example login bob password FAKE1234", "machine host.example login bob password <S>"),
            ("machine api\n  login bob\n  password FAKE1234\n\nmachine b", "machine api\n  login bob\n  password <S>\n\nmachine b"),
            ("machine a.b password 'FAKE one' x", "machine a.b password '<S>' x"),
            ("default login bob password FAKEhorse", "default login bob password <S>"),
            ("echo \"machine a.b login c password FAKE1234\" >> f", "echo \"machine a.b login c password <S>\" >> f"),
            ("localhost:5432:app:bob:FAKE1234\nx", "localhost:5432:app:bob:<S>\nx"),
            ("*:*:*:bob:FAKE:1234", "*:*:*:bob:<S>"),
            ("echo 'db.example:5432:*:bob:FAKE1234' > ~/.pgpass", "echo 'db.example:5432:*:bob:<S>' > ~/.pgpass"),
        ]);
        check_kept(&[
            "On this machine the password policy is strict",
            "every machine needs login and password access",
            "machine learning password reset",
            "the default login page asks for a password again",
            "machine a.b login bob",
            "root:x:0:0:root:/root:/bin/sh",
            // As on macOS.
            "root:*:0:0:System Administrator:/var/root:/bin/sh",
            "nobody:*:-2:-2:Unprivileged User:/var/empty:/usr/bin/false",
            "src/main.rs:12:5:error:something",
            "main.rs:1234:5:error:something",
            "a.rs:1234:use a::b::cdef",
            "00:1b:44:11:3a:b7 2001:4860:4860:0:0:0:0:8888",
            "127.0.0.1:5432:5432",
        ]);
    }

    #[test]
    fn a_password_joined_to_the_option_of_mysql_is_covered() {
        check_forms(&[
            ("mysql -u root -pFAKEhorse app", "mysql -u root -p<S> app"),
            ("mysqldump -uroot -p'FAKE one' app > x", "mysqldump -uroot -p'<S>' app > x"),
            ("/usr/bin/mariadb -p\"FAKE1234\"", "/usr/bin/mariadb -p\"<S>\""),
            ("docker exec -it mysql mysql -pFAKE1234", "docker exec -it mysql mysql -p<S>"),
            ("kubectl exec db -- mysql -pFAKE1234", "kubectl exec db -- mysql -p<S>"),
            ("ssh h \"mysql -uroot -pFAKE1234\" x", "ssh h \"mysql -uroot -p<S>\" x"),
            ("mysql -u root \\\n  -pFAKE1234", "mysql -u root \\\n  -p<S>"),
            ("mysql -e 'a; b' -pFAKE1234; ls", "mysql -e 'a; b' -p<S>; ls"),
            ("mysql -p123456", "mysql -p<S>"),
            ("docker exec db sh -c 'mysql -uroot -pFAKE1234 app'", "docker exec db sh -c 'mysql -uroot -p<S> app'"),
            ("bash -c \"mysqldump -uroot -pFAKE1234 app\" x", "bash -c \"mysqldump -uroot -p<S> app\" x"),
            ("run:\n  - mysql -uroot -pFAKE1234 app", "run:\n  - mysql -uroot -p<S> app"),
            ("sudo -E mysql -uroot -pFAKE1234", "sudo -E mysql -uroot -p<S>"),
            ("sudo -n mysql -uroot -pFAKE1234", "sudo -n mysql -uroot -p<S>"),
            ("mysql -uroot -p12345", "mysql -uroot -p<S>"),
            ("mysqldump -h mysql -p12345 app", "mysqldump -h mysql -p<S> app"),
            ("docker run --network mysql -pFAKE1 app", "docker run --network mysql -p<S> app"),
            ("time -p mysql -uroot -pFAKE1234", "time -p mysql -uroot -p<S>"),
        ]);
        check_kept(&[
            "mkdir -parents x",
            "mysql -u root -p some_db",
            "mysql -u root -p$DB_PASS",
            "mysql -u root -p\"$db_pass\"",
            "mysql -u root; ssh -p2222 host",
            "mysql -u root\nssh -p2222 host",
            "mysqldump a | ssh -p2222 host",
            "docker run --name mysql -p3306:3306 mysql:8",
            "docker run --name mysql -p3306:3306/tcp mysql:8",
            "docker run -d mysql -p127.0.0.1:3306:3306",
            "docker run --network mysql -p3306 app",
            "docker run --network=mysql -p3306 app",
            "docker run -h mysql -p3306 app",
            "docker run --link mysql -p3306 app",
            "find . -name mysql -print",
            "find /var/lib/mysql -print",
            "mysql: error -pabcd",
            "mysql -pabc",
            "ps -print",
        ]);
    }

    #[test]
    fn the_password_of_a_user_of_curl_and_wget_is_covered() {
        check_forms(&[
            ("curl -u admin:FAKEhorse http://h", "curl -u admin:<S> http://h"),
            ("curl -uadmin:FAKEhorse h", "curl -uadmin:<S> h"),
            ("curl --user admin:FAKEhorse h", "curl --user admin:<S> h"),
            ("curl --user=admin:FAKEhorse h", "curl --user=admin:<S> h"),
            ("curl -U admin:FAKEhorse h", "curl -U admin:<S> h"),
            ("curl --proxy-user admin:FAKEhorse h", "curl --proxy-user admin:<S> h"),
            ("curl -su admin:FAKEhorse h", "curl -su admin:<S> h"),
            ("curl -sSLu admin:FAKEhorse h", "curl -sSLu admin:<S> h"),
            ("curl http://h -s -u admin:FAKEhorse", "curl http://h -s -u admin:<S>"),
            ("curl -u \"admin:FAKE horse\" h", "curl -u \"admin:<S>\" h"),
            ("curl -u 'admin:FAKE;|horse' h", "curl -u 'admin:<S>' h"),
            ("curl -u admin:'FAKE horse' h", "curl -u admin:'<S>' h"),
            ("curl -u \"admin\":\"FAKEhorse\" h", "curl -u \"admin\":\"<S>\" h"),
            ("curl -u admin:'$FAKEhorse' h", "curl -u admin:'<S>' h"),
            ("curl -u admin:FAKE:horse h", "curl -u admin:<S> h"),
            ("curl -u $USER:FAKEhorse h", "curl -u $USER:<S> h"),
            ("curl -u ${U:-admin}:FAKEhorse h", "curl -u ${U:-admin}:<S> h"),
            ("sudo -E curl -u admin:FAKEhorse h", "sudo -E curl -u admin:<S> h"),
            ("time -p /usr/bin/curl -u admin:FAKEhorse h", "time -p /usr/bin/curl -u admin:<S> h"),
            ("docker exec db sh -c 'curl -u admin:FAKEhorse'", "docker exec db sh -c 'curl -u admin:<S>'"),
            ("sh -c 'sudo curl -u admin:FAKEhorse' x", "sh -c 'sudo curl -u admin:<S>' x"),
            ("sh -c \"curl -u \\\"admin:FAKEhorse\\\" h\"", "sh -c \"curl -u \\\"admin:<S>\\\" h\""),
            ("run:\n  - curl -u admin:FAKEhorse h", "run:\n  - curl -u admin:<S> h"),
            ("cd /x && curl -u admin:FAKEhorse h; ls", "cd /x && curl -u admin:<S> h; ls"),
            ("echo `curl -u admin:FAKEhorse`", "echo `curl -u admin:<S>`"),
            ("curl h \\\n  -s \\\n  -u admin:FAKEhorse", "curl h \\\n  -s \\\n  -u admin:<S>"),
            ("curl h -d '{\n \"a\": 1\n}' -u admin:FAKEhorse", "curl h -d '{\n \"a\": 1\n}' -u admin:<S>"),
            ("curl -A 'my curl client' -u admin:FAKEhorse", "curl -A 'my curl client' -u admin:<S>"),
            ("curl -u admin:FAKEhorse a; curl -u bob:FAKEmule b", "curl -u admin:<S> a; curl -u bob:<S> b"),
            ("curl -u \"admin:FAKE horse", "curl -u \"admin:<S>"),
            ("curl -d 'it'\\''s' -u admin:FAKEhorse", "curl -d 'it'\\''s' -u admin:<S>"),
            ("curl -d \"{\\\"q\\\": \\\"curl x\\\"}\" -u admin:FAKEhorse", "curl -d \"{\\\"q\\\": \\\"curl x\\\"}\" -u admin:<S>"),
            ("curl -u admin:é\u{1f511}FAKE h", "curl -u admin:<S> h"),
            ("curl -u admin:FAKEhorse -U bob:FAKEmule h", "curl -u admin:<S> -U bob:<S> h"),
            ("curl -u a:pw -x p --proxy-user bob:FAKEmule h", "curl -u a:pw -x p --proxy-user bob:<S> h"),
            ("curl -u token:FAKEhorse h", "curl -u token:<S> h"),
            ("wget --password=FAKEhorse h", "wget --password=<S> h"),
            ("wget --user=bob --http-password=FAKEhorse h", "wget --user=bob --http-password=<S> h"),
        ]);
        check_kept(&[
            "curl -u admin h",
            "curl -u \"$USER:$PASS\" h",
            "curl -u admin:$TOKEN h",
            "curl -u admin:\"${TOKEN}\" h",
            "curl -u admin:$(cat f) h",
            "curl -u admin:<password> h",
            "curl -u admin:**** h",
            "curl -s h; docker run -u 1000:1000 img",
            "curl -s h | ssh -u admin:FAKEhorse",
            "curl -s h\ndocker run -u 1000:1000 img",
            "sh -c 'curl h' && docker run -u 1000:1000 img",
            "echo `curl h` docker run -u 1000:1000 img",
            "x=$(curl h) docker run -u 1000:1000 img",
            "docker run -u 1000:1000 curlimages/curl h",
            "curl -H 'x -u admin:FAKEhorse' h",
            "curl --user-agent name:FAKEhorse h",
            "curl -ofile.u:FAKEhorse h",
            "python -u x:FAKEhorse",
            "mkdir -p a:FAKEhorse",
        ]);
    }

    #[test]
    fn the_password_of_wget_is_covered() {
        for option in ["--password", "--http-password", "--ftp-password", "--proxy-password"] {
            for (value, expected) in [("FAKEhorse", "<S>"), ("'FAKE; horse'", "'<S>'"), ("\"FAKE horse\"", "\"<S>\"")] {
                let row = |separator: &str, value: &str| format!("wget -q --user bob {option}{separator}{value} https://h/a && ls -la");
                // The rule for `password=` comes first and takes the quotes, too.
                for (separator, expected) in [(" ", expected), ("\t", expected), ("=", "<S>")] {
                    check_forms(&[(&row(separator, value), &row(separator, expected))]);
                }
            }
        }
        check_forms(&[
            ("wget https://h/a --password FAKEhorse", "wget https://h/a --password <S>"),
            ("wget https://h/a -O b --password FAKEhorse c", "wget https://h/a -O b --password <S> c"),
            ("wget --password FAKEhorse; ls", "wget --password <S>; ls"),
            ("wget --password FAKEhorse | sh", "wget --password <S> | sh"),
            ("wget --password FAKEhorse\nls -la", "wget --password <S>\nls -la"),
            ("wget --password \\\n  FAKEhorse \\\r\n  h", "wget --password \\\n  <S> \\\r\n  h"),
            ("wget --password --passwordFAKE h", "wget --password <S> h"),
            ("wget --password -FAKEhorse h", "wget --password <S> h"),
            ("wget --password '$FAKEhorse' h", "wget --password '<S>' h"),
            ("wget '--password' FAKEhorse h", "wget '--password' <S> h"),
            ("wget --password='$FAKE_HORSE' h", "wget --password=<S> h"),
            ("wget --password é\u{1f511}é\u{1f511} h", "wget --password <S> h"),
            ("wget --ftp-password FAKEhorse --http-password FAKEmule h", "wget --ftp-password <S> --http-password <S> h"),
            ("wget --password FAKEhorse a; wget --password FAKEmule b", "wget --password <S> a; wget --password <S> b"),
            ("wget --ask-password --proxy-password FAKEhorse h", "wget --ask-password --proxy-password <S> h"),
            ("sudo -E wget --password FAKEhorse h", "sudo -E wget --password <S> h"),
            ("/usr/bin/wget --password FAKEhorse h", "/usr/bin/wget --password <S> h"),
            ("x=$(wget --password FAKEhorse) ls", "x=$(wget --password <S>) ls"),
            ("echo `wget --password FAKEhorse` ls", "echo `wget --password <S>` ls"),
            ("sh -c 'wget --password FAKEhorse' x", "sh -c 'wget --password <S>' x"),
            ("sh -c \"wget --password \\\"FAKE horse\\\" h\"", "sh -c \"wget --password \\\"<S>\\\" h\""),
            (r#"{"cmd": "wget --password FAKEhorse"}"#, r#"{"cmd": "wget --password <S>"}"#),
            // The quote is cut off.
            ("wget --password \"FAKE horse…", "wget --password \"<S>"),
            ("wget --password 'FAKE horsé\r\nls -la", "wget --password '<S>\r\nls -la"),
            ("wget --password=\"FAKE horse…\nls -la", "wget --password=<S>\nls -la"),
            (r#""cmd": "wget --password \"FAKEhors…""#, r#""cmd": "wget --password \"<S>""#),
        ]);
        // The rule for `password=` takes the first word, and the one for `wget` the rest.
        assert_eq!(clean("wget '--password=FAKE horse' h"), (format!("wget '--password={SECRET_MARKER}' h"), 2));
        check_kept(&[
            "wget --ask-password https://h/a",
            // The command ends with its brackets or backticks.
            "x=$(wget h) tool --password horse",
            "x=$(wget h ) tool --password horse",
            "Run `wget h` with --password horse",
            "wget --user bob --ask-password https://h/a",
            "wget --password $PASS h",
            "wget --password \"${PASS}\" h",
            "wget --password $(cat file1234) h",
            "wget --password `cat file1234` h",
            "wget --password <password> h",
            "wget --password <your password> h",
            "wget --password **** h",
            "wget --password abc h",
            "wget --password='abc' h",
            "wget --password '' https://h/a",
            "wget --password; ls -la",
            "wget --password\nls -la",
            "wget h; tool --password horse",
            "wget -U '--password horse' h",
            "wget-log --password horse",
            "apt install wget && tool --password horse",
            "Run 'wget --password' without quotes",
            "Run `wget --password` without quotes",
            "Run `sudo wget --password` without quotes",
        ]);
    }

    /// A command that is cut off anywhere shows no part of its password from four characters on.
    #[test]
    fn a_cut_wget_command_never_shows_its_password() {
        for quote in ["", "\"", "'", "\\\""] {
            for separator in [" ", "="] {
                let start = format!("wget h --password{separator}{quote}");
                let text = format!("{start}FAKEé\u{1f511}horse{quote} --user bob");
                for (cut, _) in text.char_indices().skip(start.len() + MIN_SECRET_CHARS) {
                    let (out, hits) = clean(&text[..cut]);
                    assert!(hits == 1 && !out.contains("FAKE") && !out.contains("horse"), "{}: {out}", &text[..cut]);
                }
            }
        }
    }

    #[test]
    fn a_token_in_a_name_does_not_shorten_what_the_name_hides() {
        let hf = concat!("hf", "_FAKEfakeFAKEfakeFAKEfakeFAKEfakeFA");
        let (once, _) = clean(&format!("{hf}-passphrase: FAKE horse mule"));
        assert!(!once.contains("horse") && !once.contains("mule") && !once.contains(hf), "{once}");
    }

    #[test]
    fn the_password_of_sshpass_is_covered() {
        check_forms(&[
            ("sshpass -p FAKEhorse ssh -p 2222 host", "sshpass -p <S> ssh -p 2222 host"),
            ("sshpass -pFAKEhorse ssh host", "sshpass -p<S> ssh host"),
            ("sshpass -p 'FAKE horse' ssh host", "sshpass -p '<S>' ssh host"),
            ("sshpass -p\"FAKE horse\" ssh host", "sshpass -p\"<S>\" ssh host"),
            ("sshpass -v -p FAKEhorse ssh host", "sshpass -v -p <S> ssh host"),
            ("sshpass -P assword -p FAKEhorse ssh host", "sshpass -P assword -p <S> ssh host"),
            ("sshpass \\\n  -p FAKEhorse ssh host", "sshpass \\\n  -p <S> ssh host"),
            ("sudo -E sshpass -p FAKEhorse ssh host", "sudo -E sshpass -p <S> ssh host"),
            ("docker exec db sh -c 'sshpass -p FAKEhorse'", "docker exec db sh -c 'sshpass -p <S>'"),
            ("- sshpass -p FAKEhorse scp a h:b", "- sshpass -p <S> scp a h:b"),
        ]);
        check_kept(&[
            "sshpass -f /etc/pass.txt ssh -p 2222 host",
            "sshpass -e ssh -p 2222 host",
            "sshpass -P passphrase -e ssh host",
            "sshpass -p \"$SSH_PW\" ssh host",
            "sshpass -p $pw ssh host",
            "sshpass -e; mkdir -p a:FAKEhorse",
            "sshpass\nssh -p 2222 host",
            "apt install sshpass && mkdir -p FAKEhorse",
        ]);
    }

    #[test]
    fn tokens_of_hugging_face_and_sendgrid_are_covered() {
        let hf = concat!("hf", "_FAKEfakeFAKEfakeFAKEfakeFAKEfakeFA");
        let sg = concat!("SG", ".FAKEfake0123FAKEfake01.FAKEfake-123_FAKEfake0123FAKEfake0123FAKEfa");
        assert_eq!((hf.len(), sg.len()), (37, 69));
        for token in [hf, sg] {
            check_forms(&[(&format!("use {token}."), "use <S>."), (&format!("é\n\"{token}\""), "é\n\"<S>\"")]);
        }
        check_forms(&[(&format!("x.{sg}.bak"), "x.<S>.bak")]);
        check_kept(&[&hf[..36], &sg[..68], &format!("{sg}a"), &format!("{hf}_x"), &format!("M{sg}"), "hf_hub_download(repo_id)", "SG.example.com"]);
    }

    /// A tool cuts off a command in JSON, so the `"` at the end closes the string around it and not
    /// the `\"` before the password. That one stays, but no character before it.
    #[test]
    fn a_bare_quote_does_not_close_an_escaped_one() {
        check_forms(&[
            (r#""cmd": "curl -u \"admin:FAKEhors…""#, r#""cmd": "curl -u \"admin:<S>""#),
            ("{\n  \"cmd\": \"curl -u \\\"admin:FAKEhors…\"\n}", "{\n  \"cmd\": \"curl -u \\\"admin:<S>\"\n}"),
            (r#""cmd": "sshpass -p \"FAKEhors…""#, r#""cmd": "sshpass -p \"<S>""#),
            (r#""cmd": "sshpass -p\"FAKEhors…""#, r#""cmd": "sshpass -p<S>""#),
            (r#"curl -u \"user:FAKEé""#, r#"curl -u \"user:<S>""#),
            (r#"curl -u admin:\"FAé"é""#, r#"curl -u admin:\"<S>""#),
            (r#"curl --user=\"user:FAKEé""#, r#"curl --user=\"user:<S>""#),
            (r"curl -u \'user:FAKEé'", r"curl -u \'user:<S>'"),
            (r#"curl -u \"admin:FAKEhorse""#, r#"curl -u \"admin:<S>""#),
            (r#"sshpass -p \"FAKEhorse""#, r#"sshpass -p \"<S>""#),
            // The last `\` is escaped itself, so it belongs to the password.
            (r#"curl -u \"admin:FAKEhorse\\""#, r#"curl -u \"admin:<S>""#),
            // These are closed.
            (r#"curl -u \"admin:FAKEé\" h"#, r#"curl -u \"admin:<S>\" h"#),
            (r#"curl -u admin:\"FAKEé\" h"#, r#"curl -u admin:\"<S>\" h"#),
            (r#"curl -u "admin:FAKEé\\" h"#, r#"curl -u "admin:<S>" h"#),
            ("sshpass -p '\u{1f511}FAKE\\' h", "sshpass -p '<S>' h"),
        ]);
        // Shorter than four characters.
        check_kept(&[r#"curl -u admin:\"é"é""#, r#"sshpass -p \"é""#]);
    }

    /// The text ends, or its line does, before the quote right behind the option is closed.
    #[test]
    fn a_quote_joined_to_its_option_can_be_cut_off() {
        check_forms(&[
            ("sshpass -p\"FAKEhorse", "sshpass -p\"<S>"),
            ("sshpass -p'FAKEhorse", "sshpass -p'<S>"),
            ("sshpass -vp\"FAKE horse…", "sshpass -vp\"<S>"),
            ("sshpass -p'é\u{1f511}é\u{1f511}", "sshpass -p'<S>"),
            ("sshpass -p'$FAKEhorse", "sshpass -p'<S>"),
            ("sshpass -p\"FAKEhorse…\nls -la", "sshpass -p\"<S>\nls -la"),
            ("sshpass -p'FAKE horsé\r\nls -la", "sshpass -p'<S>\r\nls -la"),
            ("curl --user=\"bob:FAKEhorse", "curl --user=\"bob:<S>"),
            ("curl --user='bob:FAKEhorse", "curl --user='bob:<S>"),
            ("curl --proxy-user='bob:FAKE horsé…", "curl --proxy-user='bob:<S>"),
            ("curl --user=\"bob:FAKE \u{1f511}\nls -la", "curl --user=\"bob:<S>\nls -la"),
            ("curl --user='bob:FAKEhorse…\r\nls -la", "curl --user='bob:<S>\r\nls -la"),
            ("curl -u\"bob:FAKE horse…", "curl -u\"bob:<S>"),
            ("curl -su'bob:FAKE horse…\nls -la", "curl -su'bob:<S>\nls -la"),
            ("curl -u bob:\"FAKE horse…", "curl -u bob:\"<S>"),
            ("curl -ubob:'FAKE horsé\nls -la", "curl -ubob:'<S>\nls -la"),
            ("curl --user=bob:\"é\u{1f511}é\u{1f511}\nls -la", "curl --user=bob:\"<S>\nls -la"),
            // The rest of the line is still read when the string holds no password.
            ("curl --user=\"bob -u amy:FAKEhorse", "curl --user=\"bob -u amy:<S>"),
            ("curl --user=\"bob:$PW -u amy:FAKEhorse", "curl --user=\"bob:$PW -u amy:<S>"),
            ("curl -d a=\"it -u amy:FAKEhorse h", "curl -d a=\"it -u amy:<S> h"),
            // The quote behind the password closes the string around the command.
            ("{\"cmd\": \"curl -u bob:FAKEhorse\"}", "{\"cmd\": \"curl -u bob:<S>\"}"),
            ("{\"cmd\": \"sshpass -pFAKEhorse\"}", "{\"cmd\": \"sshpass -p<S>\"}"),
        ]);
        check_kept(&[
            "sshpass -p\"$SSH_PW",
            "sshpass -p\"${SSH_PW} ssh host",
            "curl --user=\"$USER:$PASS",
            "curl -u bob:\"$PASS",
            // These quotes close a string around the command.
            "Do not use \"sshpass -p\", which shows the password",
            "Use 'sshpass -p': it is short",
            "{\"cmd\": \"sshpass -p\"}",
            "{\"cmd\": \"curl --user=\"}",
            "I can't say why curl isn't here: it didn't install",
            "curl's manual says: don't",
        ]);
        // The rule of `curl` covers the end of the password first and leaves no closing quote.
        let (out, _) = clean(r#"curl -u \'bob' && sshpass -p"front1:back22"'"#);
        assert_eq!(out, format!(r#"curl -u \'bob' && sshpass -p"{SECRET_MARKER}"#));
        // A long line is cut at a number of bytes, which can be inside a character.
        for option in ["sshpass -p\"", "sshpass -vp\"", "curl --user='bob:", "curl -u bob:\"", "curl -u bob:'a", "wget --password \""] {
            for long in ["é", "\u{1f511}"] {
                let (out, hits) = clean(&format!("{option}{}", long.repeat(MAX_QUOTED)));
                assert!(hits == 1 && out.contains(&format!("{SECRET_MARKER}{long}")), "{option}");
            }
        }
    }

    /// What is found in the line of a string that is cut off is one range with it.
    #[test]
    fn the_line_of_a_cut_off_password_is_still_read() {
        check_forms(&[
            ("curl -u\"bob:FAKE\\new-horse", "curl -u\"bob:<S>"),
            ("curl -u\"bob:FAKE \\\n -u amy:FAKEhorse h", "curl -u\"bob:<S>\n -u amy:<S> h"),
            ("curl -u'bob:FAKE -u amy:FAKE\\rhorse", "curl -u'bob:<S>"),
            ("sshpass -p\"FAKE\\sshpass -p FAKEhorse", "sshpass -p\"<S>"),
            ("curl -u\"bob:FAKE\\curl -u amy:FAKEhorse", "curl -u\"bob:<S>"),
        ]);
        // The rule of `sshpass` runs later and covers its own password, also behind a `\n`.
        let (out, _) = clean("curl -u\"bob:FAKEhorse && sshpass -p FAKE\\new-mule");
        assert_eq!(out, format!("curl -u\"bob:{SECRET_MARKER} && sshpass -p {SECRET_MARKER}"));
    }

    /// What is between the password and the next `sshpass` stays, or the word of a password before
    /// them would go on into that command and not be read.
    #[test]
    fn a_cut_off_password_ends_before_the_separator_of_the_next_command() {
        for separator in [" && ", " | ", " ; ", ";", "\t||\t", " "] {
            // The range of `sshpass` takes in the marker that `curl` has left.
            for first in ["sshpass -p \"front22…\ncurl --user=\"bob:back22…", "sshpass -p front's22 ssh h; curl -u'bob:back22"] {
                let text = format!("{first}{separator}sshpass -e ssh h");
                assert_eq!(clean(&text).0, format!("sshpass -p {SECRET_MARKER}{separator}sshpass -e ssh h"), "{text}");
            }
            // Nothing but the separator is behind the quote.
            for option in ["-u\"", "-u bob:\"", "--user='bob:", "-u é:'"] {
                check_kept(&[&format!("curl {option}{separator}sshpass -e ssh h")]);
            }
        }
    }

    /// Every pair and triple of what the last rules look for, joined in the ways that text has.
    #[test]
    fn the_last_rules_never_panic_and_settle() {
        let token = concat!("sk", "-FAKEfake0123FAKEfake0123");
        let parts = [
            "", " ", "\n", "\\", "\\n", "\"", "'", "é", "\u{1f511}", "@", ":", "=", "/", ";", ",", "$", "(", "-p", "abcd1234", "://", "https://u:",
            "Basic ", "Authorization: ", "Cookie: a=", "Set-Cookie: a=", token, "DB_PASS", "MY_KEY=", "name: ", "value: ", "machine a.b ",
            "login ", "password ", "h:5432:d:u:", "mysql ", "curl ", "-u a:", "--user=", "\\\"", "sshpass ", "wget ", "--password ", "A_PWD=", "hf_", "SG.", "[REDACTED:secret]", "[REDACTED:keep-",
        ];
        for a in parts {
            for b in parts {
                for c in parts {
                    for text in [format!("{a}{b}{c}"), format!("{a}{b}é1234{c}é1234")] {
                        let (once, hits) = clean(&text);
                        assert!(hits > 0 || once == text, "{text}");
                        // A second pass only hides more.
                        let twice = clean(&once).0;
                        assert!(without_markers(&twice).chars().count() <= without_markers(&once).chars().count(), "{text}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_wrong_range_is_made_wider_and_never_shorter() {
        let text = "aéb\u{1f511}";
        for (range, expected) in [((0, 1), (0, 1)), ((1, 3), (1, 3)), ((2, 2), (1, 3)), ((0, 2), (0, 3)), ((2, 5), (1, 8)), ((4, 99), (4, 8)), ((3, 1), (1, 3))] {
            assert_eq!(widened(text, range.0, range.1), expected, "{range:?}");
        }
    }

    /// Longer texts than the test above can try in full: an opener of each rule and command, then
    /// quotes, escapes and characters of several bytes in any order. The texts are the same in
    /// each run.
    #[test]
    fn quotes_and_long_characters_behind_every_opener_never_panic() {
        const TEXTS_PER_OPENER: u64 = 400;
        const MAX_TAIL: usize = 8;
        const MAX_REPEATS: usize = 120;
        let openers = [
            "curl -u ", "curl -u", "curl -u a:", "curl --user=", "curl --proxy-user a:", "sshpass -p ", "sshpass -p", "mysql -p", "mysql -u a -p",
            "wget --password ", "wget --password=", "wget h --http-password ", "MYSQL_PWD=", "db_pwd: ", "dbPwd=", "name: A_PWD\nvalue: ",
            "password=", "\"token\": ", "\\\"token\\\": ", "token: |\n  ", "token = [", "token=\\\n", "Bearer ", "https://u:", "Authorization: Basic ",
            "Cookie: a=", "Set-Cookie: a=", "machine a.b password ", "machine a.b login c password ", "h:5432:d:u:", "API key: ", "cfg['token'] = ",
            "define('token', ", "password: str = ", "password!: string = ", "**token:** ", "**token**: `", "token:\n  - ", "token:\n  a: ",
            "tokens = [ # a\n", "-p 'token: |\\n  ", "passphrase: ", "A_KEY=", "name: token\nvalue: ", "-----BEGIN PRIVATE KEY-----", "AKIAIOSFODNN7EXAMPLE:",
            "[REDACTED:aws-key]%3A", "[REDACTED:keep-", concat!("sk", "-FAKEfake0123FAKEfake0123"), concat!("hf", "_FAKE"), concat!("SG", ".FAKE"),
        ];
        let tail = [
            "\\\"", "\\\"", "\"", "\"", "é", "\u{1f511}", "é\"", "\u{1f511}\"", "…\"", "\\", "\\\\", "'", "\\'", "é'", "FAKE", "a:", ":", " ", "\n", "\\n", "$(", ")", "`",
        ];
        let mut rng = crate::test_rng::Rng::new(0x9e37_79b9_7f4a_7c15);
        for opener in openers {
            for _ in 0..crate::test_rng::rounds(TEXTS_PER_OPENER) {
                let mut text = rng.pick(&["", "\"cmd\": \"", "é "]).to_string();
                text.push_str(opener);
                // Some rules read a word only up to a limit.
                if rng.below(4) == 0 {
                    text.push_str(rng.pick(&["", "FAKE1234", "a"]));
                    text.push_str(&rng.pick(&["b", "é", "数", "\u{1f511}"]).repeat(30 + rng.below(MAX_REPEATS)));
                }
                for _ in 0..2 + rng.below(MAX_TAIL - 1) {
                    text.push_str(rng.pick(&tail));
                }
                let (once, hits) = clean(&text);
                assert!(hits > 0 || once == text, "{text}");
                // A second pass only hides more.
                let twice = clean(&once).0;
                assert!(without_markers(&twice).chars().count() <= without_markers(&once).chars().count(), "{text}");
            }
        }
    }

    #[test]
    fn the_cost_of_the_last_rules_stays_linear() {
        const REPEATS: usize = 2_000;
        const MARGIN: u64 = 2_000;
        for unit in [
            "a://", "a://b:", "a://b:c", "a://b:c@", "a://[REDACTED:", "a://b:cdef/", "basic ", "Basic abcd", "Authorization: Basic ", "Basic\t \t",
            "Cookie: ", "Cookie: a=", "Cookie: a=b", "Set-Cookie: a=b;", "\"Cookie: a=", "Cookie:a=\\",
            concat!("sk", "-"), concat!("sk", "-a-"), concat!("ey", "J-"), concat!("ey", "J."), concat!("hv", "s."), "npm_", "xoxb-", "AIza-",
            "A_KEY=", "A_KEY=(", "A_KEY=a,", "A_PASS=", "A_PASS=f(", "A_PASS=\"", "A_PASS='\\", "A_PASS ", "a_pass: a = ", "a_pass=", "'A_PASS':",
            "a://b:c/", "a://b/@", "a://1:2/a@", "a://b:$A@", "name: token # ", "name: token #\n",
            "passphrase", "passphrase: ", "passphrase: a b\n", "secrets:\n  passphrase: abcd e\n", "A_PASSPHRASE=abcd e\n", "- - passphrase: ", "passphrase=", "passphrase=f(", "passphrase: a, ", "\"passphrase: ", "passphrase: $A ", "-passphrase=a ",
            "passphrase: {}\", ", "passphrase: a<b>, ", "passphrase: null # ",
            "name:", "name: token\n", "name: token,", "name: token,value:", "name: token\nvalue: abc\n", "name: token\nvalue: $(", "name: token,value: *",
            "machine ", "machine a.b ", "machine a.b login ", "machine login ", "default login ", "password ", "a:1234:", "a:1234:b:c:", "*:",
            "mysql ", "mysql -p", "mysql -p$", "mysql -p'", "mysql -p\"", "mysql -e '", "mysql \\", "/mysql", "-- mysql ", "mysql -pa ",
            "curl ", "curl -u ", "curl -u a:", "curl \"", "curl '", "curl \\", "curl -d \"a\" ", "curl a'b ", "curl $( ", "curl \\\"a ", "-u a:", "-u'a:", "curl -u'", "curl -u a:\"", "sshpass ", "sshpass -p ", "sshpass -p '", "sshpass -p\"", "sshpass -e ", "sshpass -f ",
            "wget ", "wget --password ", "wget --password '", "wget --password \"", "wget --password \\\"", "wget --password=", "wget --password='", "wget \\", "wget $( ", "wget --password <", "--password ", "A_PWD=", "A_PWD=\"", "A_PWD=/", "A_PWD=$A", "a_pwd=",
            "A_PWD=/a;", "A_PWD=$A&", "A_PWD=`a`,", "a_pwd=horse;", "a_pwd=FAKE1234;", "a_pwd=FAKE1234(;", "a_pwd=é数\u{1f511};", "a_pwd=é数1", "A_PWD=é数\u{1f511};", "A_PWD=;", "A_PWD=&f(", "A_PWD=null;", "A_PWD=x,B=[REDACTED:secret],", "a_pwd=x,B=[REDACTED:secret],", "A_PWD=x,A_PASS=[REDACTED:secret] ", "A_PWD=x,A_PWD=x,A_PASS=[REDACTED:secret])", "A_PWD=f(a,", "A_PWD=f(a;)", "A_PWD=abcd;B=[REDACTED:secret];", "A_PWD=[REDACTED:secret];", "A_PWD=;", "A_PWD= ",
            "A_PWD=abcd[", "A_PWD=/a[REDACTED:a", "A_PWD='/a", "'A_PWD':", "name: A_PWD\nvalue: /a;", "hf_", "hf_a.", "SG.", "SG.a.",
        ] {
            let cost = |repeats: usize| {
                let text = unit.repeat(repeats);
                crate::test_cost::measure(|| redact(&text).1).1
            };
            let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
            assert!(once > REPEATS as u64 && twice <= 2 * once + MARGIN, "{unit:?}: {once}, then {twice}");
        }
    }

    /// The guide names these as not covered.
    #[test]
    fn known_limits_of_named_and_paired_secrets() {
        let before_github = format!("FAKE_value_0123:{}", GITHUB[0]);
        for (text, expected) in [
            (r#"token="AB CD""FAKE VALUE" next"#, r#"token=[REDACTED:secret]"FAKE VALUE" next"#),
            (r#"token=ab"CD EF"\nFAKETAIL next"#, r"token=[REDACTED:secret]\nFAKETAIL next"),
            (r#"token=ab"CD EF"\rFAKETAIL next"#, r"token=[REDACTED:secret]\rFAKETAIL next"),
            (r#"token=ab"CD EF"\tFAKETAIL next"#, r"token=[REDACTED:secret]\tFAKETAIL next"),
            (r#"token=\\\"FAKE VALUE\\\""#, r#"token=\\\"FAKE VALUE\\\""#),
            (&before_github, "FAKE_value_0123:[REDACTED:github-token]"),
        ] {
            assert_eq!(clean(text).0, expected, "{text}");
        }
    }

    #[test]
    fn only_a_long_mixed_base64_run_looks_like_a_key_line() {
        let line = "FAKE+od1".repeat(5);
        assert!(holds_key_line(&line) && holds_key_line(&format!("7:{line}/=\nab")));
        for text in [
            &line[1..],
            "0123456789abcdef0123456789abcdef0123456789abcdef",
            "/Users/bob/Projects/App2/src/components/main/index",
            "a sentence with Many words and 1 digit, but no long run",
        ] {
            assert!(!holds_key_line(text), "{text}");
        }
    }

    #[test]
    fn the_cost_of_repeated_starts_stays_linear() {
        const REPEATS: usize = 2_000;
        let unit_costs = [
            "token=\"\"\"a\n",
            "token=\"\"\"\n",
            "token=\"\"\"\\",
            "token=''' x token=\"\"\" ",
            "token:\"\"\"\n",
            "-----BEGIN PRIVATE KEY-----\n",
            "-----BEGIN PRIVATE KEY-----\n[REDACTED:secret]\n",
            "-----END PRIVATE KEY-----\n",
            "define('token', ",
            "define(     'token',",
            "AKIAIOSFODNN7EXAMPLE%3A",
            "AKIAIOSFODNN7EXAMPLE%3A,",
            "AKIAIOSFODNN7EXAMPLE%3A[REDACTED:secret],",
            "[REDACTED:aws-key]%3A",
            "[REDACTED:aws-key]%3A[REDACTED:secret],",
            "AKIAIOSFODNN7EXAMPLE%3A12&",
            "AKIAIOSFODNN7EXAMPLE    ",
            "API key: ",
            "API key: \"\"\"",
            "token: a =",
            "token: a = \"",
            "token: a, a, a, a, a, a, a, a",
            "token: &'static str, ",
            "token: &'static str",
            "token:[u8;",
            "token_count:12345",
            "token.rs:12:5:",
            "**token:** a",
            "**token**: `",
            "**token**:a",
            "**token** : a",
            "**token:** token:",
            "**token:** a1token = ",
            "**token:** ab12,token=",
            "token: str = a1,token:",
            "token: [a; ",
            "API key: abcd1234token:",
            "cfg['token'] = abcd1234,token:",
            r"token:\\n\\n",
            r"token:\\r\\n  a token",
            r"a token: |\\u000a",
            r"token: |\\t ",
            r"a 'token' [ token: [\\n",
            "AKIAIOSFODNN7EXAMPLE a=",
            "token=AKIAIOSFODNN7EXAMPLE,password: a:",
            "API key: \"AKIAIOSFODNN7EXAMPLE\" token: ",
            "a = AKIAIOSFODNN7EXAMPLE",
            "token=\"AKIAIOSFODNN7EXAMPLE a\" ",
            r"AKIAIOSFODNN7EXAMPLE%3A\",
            r"token: |\n",
            r"token: [\n\n",
            "cfg['token'] = a:[REDACTED:secret]_a,token:",
            "cfg['token'] = a:[REDACTED:secret]_a ",
            "Secrets:\n\n",
            "Secrets:\n\n**API_TOKEN**: ab12\n",
            "secrets:\n token: str = ",
            "secrets:\n define('token', a1token:",
            "secrets:\n access key: ",
            "secrets:\ntoken=**token**: ",
            r"token:\\n\\n**token**: ",
            "secrets:\n  db: abcd1234\n",
            "secrets:\n  - db: 'abcd",
            "tokens: [ # a\n",
            "tokens: [ # a\n\"abcd1234\", ",
            "tokens: [ # a\n'",
            "tokens: [ # a\n\"\\",
            "[ [ // a",
            ",# tokens: [ #\n",
            ",# tokens: [ #\r\n",
            ", # tokens: [ // a\n",
            "tokens: [ # a\n\"secret: [ # b\",\n",
            "\"secret: [ # b\",\n",
            "secrets:\n  database: abcd1234\n",
            "secrets:\n  [REDACTED:secret] abcd1234\n",
            "secrets:\n  \"database\": \"abcd1234\"\n",
            ",# tokens: [\n",
            "tokens: [\na1b2c3d4 token=\\\na1b2c3d4 'token: |\n",
            "tokens: [\n",
            "tokens: [\n,",
            "tokens=(\n# a\n",
            "tokens=(\nabcd1234 ",
            "tokens=(\n'a' \"",
            r"tokens: [\n",
            r"tokens: [\n,# ",
            "x\\n tokens: [\\n,\n",
            r"token: |\n  a",
            "x 'token: |\n",
            "x 'token: |\n  token: ",
            "token=\\\n",
            "token=\\\n'",
            "token!: a = '",
            "token: a = ((\"\\",
            "API key: a = (",
        ];
        for unit in unit_costs {
            let cost = |repeats: usize| {
                let text = unit.repeat(repeats);
                let (_, cost) = crate::test_cost::measure(|| (redact(&text).1, redact_closed_keys(&text).len()));
                cost
            };
            let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
            assert!(once > 0 && twice <= 2 * once + 400, "{unit:?}: {once}, then {twice}");
        }
        // One heading, and a long run or a long line below it.
        for heading in ["secrets:\n", "secrets:\n  ", "secrets:\n  a: ", "secrets:\n**token**: ", "secrets:\ntoken: str = ", "x 'token: |\n  ", "tokens: [\n", "token=\\\n"] {
            for unit in ["-", " ", "- ", "\n ", "a", "a ", "token:", "a: ", " a:\n ", "\\", "**token**: ", "'", "\"\"\"a ", "- a: abcd1234\n  ", "# ", "[ ", ",", "#\n", "a1b2c3d4 ", "|", "-1", "("] {
                let cost = |repeats: usize| {
                    let text = format!("{heading}{}", unit.repeat(repeats));
                    crate::test_cost::measure(|| redact(&text).1).1
                };
                let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
                assert!(twice <= 2 * once + 400, "{heading:?} {unit:?}: {once}, then {twice}");
            }
        }
        // Lines above the headings, which are not read again for each first member.
        let cost = |repeats: usize| {
            let text = "a: b\n".repeat(repeats) + &"secrets:\n  database: abcd1234\n".repeat(repeats);
            crate::test_cost::measure(|| redact(&text).1).1
        };
        let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
        assert!(twice <= 2 * once + 400, "{once}, then {twice}");
        // Many names in one word, alone and below a heading.
        for unit in [
            "token:str=",
            "&token:a=b",
            "token:x=",
            "st=secrets:",
            "secrets=secrets:",
            "[REDACTED:bearer]=secrets:",
            "token:a::token=",
            "token::token:a=",
            "'secrets: #",
            "'token:\n\\n",
            "token: str = 'a token",
            "secrets: x, setenv('token', 'a token' ",
            "token \"\"\"\"   ",
        ] {
            for heading in ["", "secrets:\n", "Secrets:\n\ntoken: str = ", "secrets:\n**token**: ", "secrets:\nsetenv('token', "] {
                let cost = |repeats: usize| {
                    let text = format!("{heading}{}", unit.repeat(repeats));
                    crate::test_cost::measure(|| redact(&text).1).1
                };
                let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
                assert!(twice <= 2 * once + 400, "{heading:?} {unit:?}: {once}, then {twice}");
            }
        }
        // Two kinds of lines, all of the first before the second.
        for (first, second) in [
            ("printf 'tokens: [\\n a1b2c3d4 a1b2c3d4 ]\n", "tokens=(\na1b2c3d4 )\n"),
            ("tokens: [\\n a1b2c3d4 a1b2c3d4 ]\n", "x 'token: |\n  abcd\n  abcd\n"),
            ("tokens=(\na1b2c3d4 )\n", "x 'token: |\\n  abcd\\n  abcd\n"),
        ] {
            let cost = |repeats: usize| {
                let text = format!("{}{}", first.repeat(repeats), second.repeat(repeats));
                crate::test_cost::measure(|| redact(&text).1).1
            };
            let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
            assert!(twice <= 2 * once + 400, "{first:?} {second:?}: {once}, then {twice}");
        }
        // One start, and a long run behind it.
        for unit in ["-", "-a", "-a.", "_a", ":a", "=a,"] {
            let cost = |repeats: usize| {
                let text = format!("cfg['token'] = {SECRET_MARKER}{}", unit.repeat(repeats));
                crate::test_cost::measure(|| redact(&text).1).1
            };
            let (once, twice) = (cost(REPEATS), cost(2 * REPEATS));
            assert!(once > REPEATS as u64 && twice <= 2 * once + 200, "{unit:?}: {once}, then {twice}");
        }
    }
}
