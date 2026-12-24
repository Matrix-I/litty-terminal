//! Zero-dependency regular expressions for find-in-terminal, replacing the
//! `regex` crate (~900 KB binary + large heap DFA caches).
//!
//! Semantics follow the `regex` crate: leftmost-first matches (earlier
//! alternation branches and lazy quantifiers win), and non-overlapping
//! iteration that skips an empty match right after the previous match.
//! Differences, kept for size: `^`/`$` always match at line breaks, `\d` is
//! ASCII, and Unicode (`\w`, `\s`, `\b`, case folding) comes from `std`
//! tables (see [`syntax`]).
//!
//! Supported syntax: `.`, `^`, `$`, `\b`, `\B`, `\z`, `\d`/`\D`, `\w`/`\W`,
//! `\s`/`\S`, classes `[a-z0-9_]` / `[^...]`, flags `(?i)` / `(?s)`, groups
//! `(...)` / `(?:...)` / `(?i:...)`, alternation `|`, and greedy or lazy
//! `*`, `+`, `?`, `{m}`, `{m,}`, `{m,n}`.
//!
//! Matching is a single-pass PikeVM ([`exec`]) that only starts threads where
//! a SIMD prefilter ([`prefilter`], [`simd`]) finds a possible match start.
//! Patterns without metacharacters skip the NFA entirely.
//!
//! Listing all matches is linear in the text while `(text bytes + 1) * NFA
//! instructions` fits 2^27 bits (about 19 MB of text at 7 instructions, 64 KB
//! at the 2048 limit); past that, a pattern like `\w*[@#]|a` is quadratic.
//! A search that fills the backtracker's job stack reads on with the PikeVM
//! too. That stays linear for ordinary patterns, but a loop with a fixed step
//! of several chars, over unbroken runs of 100,000 chars or more, can make
//! several such searches read the same tail.

mod backtrack;
mod compile;
mod exec;
mod prefilter;
mod simd;
mod syntax;

use std::ops::Range;

use compile::{Inst, Prog};
use exec::Scratch;
pub use simd::find_literal_cs;
use simd::LiteralFinder;

/// Longest pattern accepted, in chars. The find box compiles on the main thread
/// at every refresh, and parsing, or copying a literal, takes time in proportion
/// to the length. The longest pattern of use is a class at its member limit:
/// 16,384 ranges such as `a-z` take 49,154 chars. A literal other than a plain
/// substring stops at 2,048 instructions, far below.
pub const MAX_PATTERN_CHARS: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    #[inline]
    pub fn start(&self) -> usize {
        self.start
    }

    #[inline]
    pub fn end(&self) -> usize {
        self.end
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    #[inline]
    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }

    #[inline]
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

#[derive(Clone, Debug)]
enum Engine {
    /// Plain substring (ASCII case-insensitive when built so).
    Literal(LiteralFinder),
    Nfa(Prog),
}

#[derive(Clone, Debug)]
pub struct Regex {
    engine: Engine,
}

impl Regex {
    /// Compile a regular expression with default flags (case-sensitive).
    pub fn new(pattern: &str) -> Result<Self, &'static str> {
        Self::with_options(pattern, false, true)
    }

    /// Compile `pattern` as a regex (`regex_mode`) or as a literal string,
    /// optionally case-insensitive.
    pub fn with_options(pattern: &str, case_insensitive: bool, regex_mode: bool) -> Result<Self, &'static str> {
        // Stops at the limit, however long the pattern is.
        if pattern.chars().nth(MAX_PATTERN_CHARS).is_some() {
            return Err("regex pattern too long");
        }
        let literal = if regex_mode { unescape_literal(pattern) } else { Some(pattern.to_string()) };
        // The SIMD substring engine folds ASCII only; other case-insensitive
        // literals go through the NFA, which folds Unicode.
        let engine = match literal {
            Some(lit) if !case_insensitive || lit.is_ascii() => Engine::Literal(LiteralFinder::new(lit.as_bytes(), case_insensitive)),
            Some(lit) => Engine::Nfa(Prog::compile(&syntax::literal(&lit, case_insensitive))?),
            None => Engine::Nfa(Prog::compile(&syntax::parse(pattern, case_insensitive)?)?),
        };
        Ok(Self { engine })
    }

    /// Find the first match in `text` starting at or after `pos`.
    pub fn find_at<'t>(&self, text: &'t str, pos: usize) -> Option<Match<'t>> {
        self.find_at_with(text, pos, &mut None)
    }

    /// `find_at` reusing `scratch`, which is filled on first use by an NFA program.
    fn find_at_with<'t>(&self, text: &'t str, pos: usize, scratch: &mut Option<Scratch>) -> Option<Match<'t>> {
        if pos > text.len() {
            return None;
        }
        let (start, end) = match &self.engine {
            Engine::Literal(finder) => {
                let start = pos + finder.find(&text.as_bytes()[pos..])?;
                (start, start + finder.needle().len())
            }
            Engine::Nfa(prog) => prog.find_at(text, pos, scratch.get_or_insert_with(|| Scratch::new(prog)))?,
        };
        Some(Match { text, start, end })
    }

    /// Whether some match can contain `\n`; when not, every match lies within one line.
    pub fn can_match_newline(&self) -> bool {
        match &self.engine {
            Engine::Literal(finder) => finder.needle().contains(&b'\n'),
            Engine::Nfa(prog) => prog.insts.iter().any(|inst| match inst {
                Inst::Byte { b, .. } => *b == b'\n',
                Inst::Set { class, .. } => prog.classes[*class].matches_ascii(b'\n'),
                Inst::Any { dot_all, .. } => *dot_all,
                Inst::Char { .. } | Inst::Assert { .. } | Inst::Split { .. } | Inst::Jump { .. } | Inst::Match => false,
            }),
        }
    }

    /// Whether every match is exactly one char and that char alone decides it
    /// (no assertion, no repetition), so the matches of any part of a text are
    /// the whole text's matches there. `false` for patterns not proven so.
    pub fn matches_one_char(&self) -> bool {
        match &self.engine {
            Engine::Literal(finder) => std::str::from_utf8(finder.needle()).is_ok_and(|n| n.chars().count() == 1),
            Engine::Nfa(prog) => match &prog.insts[prog.start] {
                Inst::Byte { next, .. } | Inst::Char { next, .. } | Inst::Set { next, .. } | Inst::Any { next, .. } => {
                    matches!(prog.insts[*next], Inst::Match)
                }
                Inst::Assert { .. } | Inst::Split { .. } | Inst::Jump { .. } | Inst::Match => false,
            },
        }
    }

    /// Iterate over all non-overlapping matches in `text`.
    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> Matches<'r, 't> {
        Matches { re: self, text, last_end: 0, last_match_end: None, scratch: None }
    }
}

pub struct Matches<'r, 't> {
    re: &'r Regex,
    text: &'t str,
    last_end: usize,
    last_match_end: Option<usize>,
    scratch: Option<Scratch>,
}

impl<'t> Iterator for Matches<'_, 't> {
    type Item = Match<'t>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.last_end > self.text.len() {
                return None;
            }
            let m = self.re.find_at_with(self.text, self.last_end, &mut self.scratch)?;
            if m.is_empty() {
                let ch_len = self.text[m.end..].chars().next().map_or(1, char::len_utf8);
                self.last_end = m.end + ch_len;
                // An empty match right after the previous match is skipped.
                if self.last_match_end == Some(m.end) {
                    continue;
                }
                self.last_match_end = Some(m.end);
                return Some(m);
            }
            self.last_end = m.end;
            self.last_match_end = Some(m.end);
            return Some(m);
        }
    }
}

/// The literal text of `pattern` when it has no active regex metacharacters.
fn unescape_literal(pattern: &str) -> Option<String> {
    const META: &[char] = &['.', '*', '+', '?', '(', ')', '[', ']', '{', '}', '^', '$', '|'];
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            _ if META.contains(&c) => return None,
            // Escaped punctuation is literal; class escapes (`\d`, `\b`, ...) need the NFA.
            '\\' => match chars.next()? {
                esc if META.contains(&esc) || matches!(esc, '\\' | '/' | '-') => out.push(esc),
                _ => return None,
            },
            _ => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
