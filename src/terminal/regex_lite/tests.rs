use super::compile::Class;
use super::prefilter::Prefilter;
use super::simd::ByteSet;
use super::syntax::{is_word_char, lower, upper, ClassItem};
use super::*;
use crate::test_rng::{rounds, Rng};

#[test]
fn literal_fast_path_and_smart_case() {
    let re_cs = Regex::with_options("foo.bar", false, false).unwrap();
    let m: Vec<_> = re_cs.find_iter("xx foo.bar FOO.BAR fooXbar").map(|m| m.as_str()).collect();
    assert_eq!(m, ["foo.bar"]);

    let re_ci = Regex::with_options("foo.bar", true, false).unwrap();
    let m_ci: Vec<_> = re_ci.find_iter("xx foo.bar FOO.BAR fooXbar").map(|m| m.as_str()).collect();
    assert_eq!(m_ci, ["foo.bar", "FOO.BAR"]);
}

#[test]
fn nfa_quantifiers_classes_and_alternation() {
    let re = Regex::new(r"ERR_\d{2,4}|WARN_[A-Z]+").unwrap();
    let m: Vec<_> = re.find_iter("ok ERR_1 bad ERR_4200 and WARN_DISK!").map(|m| m.as_str()).collect();
    assert_eq!(m, ["ERR_4200", "WARN_DISK"]);
}

#[test]
fn anchors_and_word_boundaries() {
    let re = Regex::new(r"^foo\b.*bar$").unwrap();
    assert!(re.find_at("foo_1 bar", 0).is_none());
    assert_eq!(re.find_at("foo 123 bar", 0).map(|m| m.as_str()), Some("foo 123 bar"));
}

#[test]
fn nfa_scan_allocates_once_not_per_match() {
    let re = Regex::new(r"ERR_\d{4}").unwrap();
    let text = "ERR_0001 ok ".repeat(500);
    let mut count = 0;
    let allocations = crate::test_alloc::allocations(|| count = re.find_iter(&text).count());
    assert_eq!(count, 500);
    // Scratch buffers are built once per scan, never once per match.
    assert!(allocations <= 8, "{allocations} allocations for 500 matches");
}

#[test]
fn find_iter_matches_agree_with_find_at() {
    let re = Regex::new(r"ERR_\d{2,4}|WARN_[A-Z]+").unwrap();
    let text = "ok ERR_1 bad ERR_4200 and WARN_DISK! ERR_77 end";
    let via_iter: Vec<_> = re.find_iter(text).map(|m| m.range()).collect();
    let mut via_at = Vec::new();
    let mut pos = 0;
    while let Some(m) = re.find_at(text, pos) {
        via_at.push(m.range());
        pos = m.end();
    }
    assert_eq!(via_iter, via_at);
    assert_eq!(via_iter.len(), 3);
}

fn all_matches(prog: &Prog, text: &str) -> Vec<(usize, usize)> {
    let mut scratch = Scratch::new(prog);
    let (mut pos, mut out) = (0, Vec::new());
    while let Some((start, end)) = prog.find_at(text, pos, &mut scratch) {
        out.push((start, end));
        pos = if end > start { end } else { end + text[end..].chars().next().map_or(1, char::len_utf8) };
        if pos > text.len() {
            break;
        }
    }
    out
}

/// `prog` as a plain PikeVM: no prefilter, no linear shortcut.
fn unfiltered(prog: &Prog) -> Prog {
    Prog { prefilter: Prefilter::None, linear: false, required: None, ..prog.clone() }
}

/// Matches found by the PikeVM alone, without prefilter or backtracker.
fn pike_matches(prog: &Prog, text: &str) -> Vec<(usize, usize)> {
    let plain = unfiltered(prog);
    let mut scratch = Scratch::new(&plain);
    let (mut pos, mut out) = (0, Vec::new());
    while let Some((start, end)) = plain.find_pike(text, pos, &mut scratch) {
        out.push((start, end));
        pos = if end > start { end } else { end + text[end..].chars().next().map_or(1, char::len_utf8) };
        if pos > text.len() {
            break;
        }
    }
    out
}

fn nfa(pattern: &str) -> Prog {
    match Regex::new(pattern).unwrap().engine {
        Engine::Nfa(prog) => prog,
        Engine::Literal(_) => panic!("{pattern} compiled to a literal"),
    }
}

#[test]
fn linear_fast_path_agrees_with_the_full_nfa() {
    let texts = [
        "ERR_0001 ERR_12 ERR_1234 xERR_9999 ERR_ERR_0042",
        "héllo wörld 日本語 ERR_5678 naïve",
        "foo.bar fooXbar FOO.BAR foo\nbar",
        "",
        "ERR_",
    ];
    for (pattern, ci) in [(r"ERR_\d{4}", false), (r"foo.bar", true), (r"w.rld", false), (r"\w\w\s", false), (r"é.l", false)] {
        let Engine::Nfa(prog) = Regex::with_options(pattern, ci, true).unwrap().engine else { continue };
        assert!(prog.linear, "{pattern} should be linear");
        let mut full = prog.clone();
        full.linear = false;
        for text in texts {
            assert_eq!(all_matches(&prog, text), all_matches(&full, text), "{pattern:?} on {text:?}");
        }
    }
}

#[test]
fn branching_programs_are_not_linear() {
    for pattern in [r"ERR_\d{2,4}", r"a|b", r"^foo", r"a*b", r"x\b"] {
        let Engine::Nfa(prog) = Regex::new(pattern).unwrap().engine else { panic!("{pattern}") };
        assert!(!prog.linear, "{pattern}");
    }
}

fn found(pattern: &str, ci: bool, regex: bool, text: &str) -> Vec<String> {
    let re = Regex::with_options(pattern, ci, regex).unwrap();
    re.find_iter(text).map(|m| m.as_str().to_string()).collect()
}

#[test]
fn alternation_prefers_the_leftmost_first_branch() {
    assert_eq!(found("a|ab", false, true, "ab"), ["a"]);
    assert_eq!(found("ab|a", false, true, "ab"), ["ab"]);
    assert_eq!(found("samwise|sam", false, true, "samwise"), ["samwise"]);
    assert_eq!(found("sam|samwise", false, true, "samwise"), ["sam"]);
}

#[test]
fn lazy_quantifiers_take_the_shortest_match() {
    assert_eq!(found("a+?", false, true, "aaa"), ["a", "a", "a"]);
    assert_eq!(found("a{2,3}?", false, true, "aaaaa"), ["aa", "aa"]);
    assert_eq!(found("<.+?>", false, true, "<a><b>"), ["<a>", "<b>"]);
    assert_eq!(found("<.+>", false, true, "<a><b>"), ["<a><b>"]);
}

#[test]
fn empty_matches_follow_regex_crate_iteration() {
    assert_eq!(found("a*", false, true, "baaa"), ["", "aaa"]);
    assert_eq!(found("x*|b", false, true, "b"), ["", ""]);
}

#[test]
fn word_and_space_classes_are_unicode() {
    assert_eq!(found(r"\w+", false, true, "Tiếng Việt!"), ["Tiếng", "Việt"]);
    assert_eq!(found(r"\W+", false, true, "Tiếng Việt!"), [" ", "!"]);
    assert_eq!(found(r"\bViệt\b", false, true, "Tiếng Việt xViệt"), ["Việt"]);
    assert_eq!(found(r"a\sb", false, true, "a\u{a0}b a\u{3000}b"), ["a\u{a0}b", "a\u{3000}b"]);
    assert_eq!(found(r"[\s\S]", false, true, "aS"), ["a", "S"]);
    assert_eq!(found(r"[^\w]", false, true, "ế-"), ["-"]);
    // A decomposed Vietnamese letter stays one word.
    assert_eq!(found(r"\w+", false, true, "Vie\u{302}\u{323}t"), ["Vie\u{302}\u{323}t"]);
}

#[test]
fn digit_class_stays_ascii() {
    assert_eq!(found(r"\d+", false, true, "٣12"), ["12"]);
}

#[test]
fn case_insensitive_matching_folds_unicode() {
    assert_eq!(found("tiếng", true, false, "TIẾNG Tiếng tiếng"), ["TIẾNG", "Tiếng", "tiếng"]);
    assert_eq!(found("tiếng", true, true, "TIẾNG Tiếng"), ["TIẾNG", "Tiếng"]);
    assert_eq!(found("(?i)việt", false, true, "VIỆT"), ["VIỆT"]);
    assert_eq!(found("(?i)[à-ỹ]+", false, true, "ẾẠ"), ["ẾẠ"]);
    assert_eq!(found("(?i)[a-c]x", false, true, "BX"), ["BX"]);
    assert_eq!(found("ếch", true, false, "con ẾCH"), ["ẾCH"]);
}

#[test]
fn case_insensitive_literal_scan_handles_every_offset() {
    let needle = "error_code";
    for len in needle.len()..80usize {
        for at in 0..=len - needle.len() {
            let mut text: String = "x".repeat(len);
            text.replace_range(at..at + needle.len(), "ErRoR_CoDe");
            assert_eq!(found(needle, true, false, &text), ["ErRoR_CoDe"], "len={len} at={at}");
        }
    }
    // Bytes that only equal the needle after `| 0x20` must not match.
    assert!(found("a_", true, false, "\x01\x7f A\x7f").is_empty());
}

#[test]
fn inner_literal_candidates_skip_non_char_boundaries() {
    assert_eq!(found(r"\d{4}-\d{2}", false, true, "é234-56 2026-10-29"), ["2026-10"]);
    // `.` is one char, not one byte, so it cannot anchor a fixed byte offset.
    assert_eq!(found(r"..-\d", false, true, "é-1 xé-1 ab-2"), ["xé-1", "ab-2"]);
}

#[test]
fn prefiltered_scans_agree_with_unfiltered_scans() {
    let texts = [
        "Log line 00001 2026-10-29 error_code=ERR_0001 status=CRITICAL WARN_DISK é\nERR_12 err_9 ERRx WARN tiếng Việt\n",
        "é234-56 x2026-10-29 ERR_ERR_1 WARNWARN_A",
        "",
        "ERR",
    ];
    for pattern in [
        r"ERR_\d{4}",
        r"ERR_\d{2,4}",
        r"\d{4}-\d{2}",
        r"status=\w+",
        r"ERR|WARN",
        r"(?i)err_\d+",
        r"WARN_[A-Z]+|ERR_\d+",
        r"^Log",
        r"\w+$",
        r"[EW][RA]",
        r"t.ếng",
        r"x?ERR",
        r"(?i)tiếng|việt",
        r"\bWARN\b",
    ] {
        let prog = nfa(pattern);
        assert!(!matches!(prog.prefilter, Prefilter::None), "{pattern} should have a prefilter");
        let plain = unfiltered(&prog);
        for text in texts {
            let fast = all_matches(&prog, text);
            assert_eq!(fast, all_matches(&plain, text), "{pattern} on {text:?}");
            assert_eq!(fast, pike_matches(&prog, text), "{pattern} on {text:?} (pikevm)");
        }
        assert!(!all_matches(&prog, texts[0]).is_empty(), "{pattern} should match the sample");
    }
}

#[test]
fn prefilter_picks_the_strongest_literal() {
    let literal = |pattern: &str| match nfa(pattern).prefilter {
        Prefilter::Literal { finder, offset } => Some((String::from_utf8(finder.needle().to_vec()).unwrap(), offset)),
        _ => None,
    };
    assert_eq!(literal(r"ERR_\d{2,4}"), Some(("ERR_".into(), 0)));
    assert_eq!(literal(r"(?i)Err_\d+"), Some(("err_".into(), 0)));
    assert_eq!(literal(r"\d{4}-\d{2}"), Some(("-".into(), 4)));
    assert_eq!(literal(r"[a-z]{2}\bfoo"), Some(("foo".into(), 2)));
    assert_eq!(literal(r"..-\d"), None, "`.` has no fixed byte width");
    assert!(matches!(nfa("ERR|WARN").prefilter, Prefilter::Literals { .. }));
    assert!(matches!(nfa(r"\d+\.").prefilter, Prefilter::FirstByte(_)));
    assert!(matches!(nfa(r".*x").prefilter, Prefilter::None));
    assert!(matches!(nfa(r"a*").prefilter, Prefilter::None), "can match empty");
}

/// Deterministic pseudo-random bytes from a small alphabet, so needles recur.
fn lcg_bytes(seed: &mut u64, len: usize) -> Vec<u8> {
    const ALPHABET: &[u8] = b"aAbB_-\x7f\xc3";
    (0..len)
        .map(|_| {
            *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ALPHABET[(*seed >> 33) as usize % ALPHABET.len()]
        })
        .collect()
}

#[test]
fn simd_scanners_agree_with_naive_search() {
    let mut seed = 7;
    for round in 0..4000 {
        let hay = lcg_bytes(&mut seed, round % 97);
        let needle = lcg_bytes(&mut seed, 1 + round % 5);
        for ci in [false, true] {
            let finder = LiteralFinder::new(&needle, ci);
            let naive = hay.windows(needle.len()).position(|w| if ci { w.eq_ignore_ascii_case(&needle) } else { w == needle.as_slice() });
            assert_eq!(finder.find(&hay), naive, "ci={ci} needle={needle:?} hay={hay:?}");
        }
        assert_eq!(find_literal_cs(&hay, &needle), hay.windows(needle.len()).position(|w| w == needle.as_slice()));
        let mut bits = [false; 256];
        needle.iter().for_each(|&b| bits[b as usize] = true);
        let set = ByteSet::new(bits);
        let from = round % 7;
        let naive = hay.iter().enumerate().skip(from).find(|&(_, b)| bits[*b as usize]).map(|(i, _)| i);
        assert_eq!(set.find(&hay, from), naive, "set={needle:?} hay={hay:?} from={from}");
    }
}

/// Text and needle letters of the random literal test: few, so partial matches
/// pile up, with both cases and a two-byte char.
const LITERAL_ALPHABET: &[&str] = &["a", "a", "a", "A", "b", "é", "É"];

fn letters(rng: &mut Rng, count: usize) -> String {
    (0..count).map(|_| *rng.pick(LITERAL_ALPHABET)).collect()
}

/// Every non-overlapping match, left to right, trying each position in turn.
fn naive_matches(hay: &[u8], needle: &[u8], ci: bool) -> Vec<usize> {
    let (mut pos, mut found) = (0, Vec::new());
    while pos + needle.len() <= hay.len() {
        let window = &hay[pos..pos + needle.len()];
        if if ci { window.eq_ignore_ascii_case(needle) } else { window == needle } {
            found.push(pos);
            pos += needle.len();
        } else {
            pos += 1;
        }
    }
    found
}

#[test]
fn literal_search_agrees_with_naive_search_on_overlapping_text() {
    let mut rng = Rng::new(0x5EA2C4);
    for _ in 0..rounds(3000) {
        // A needle that repeats a short period, or one letter and then a
        // tail, in a text made of its near misses: that is what sends the
        // search to its linear fallback. Most are long enough to be counted.
        let mut needle = if rng.below(2) == 0 {
            let period_len = 1 + rng.below(4);
            letters(&mut rng, period_len).repeat(8 + rng.below(40))
        } else {
            letters(&mut rng, 1).repeat(8 + rng.below(80))
        };
        let tail_len = rng.below(3);
        needle.push_str(&letters(&mut rng, tail_len));
        let first = &needle[..needle.chars().next().map_or(0, char::len_utf8)];
        let mut hay = String::new();
        for _ in 0..rng.below(16) {
            let mut cut = rng.below(needle.len() + 1);
            while !needle.is_char_boundary(cut) {
                cut -= 1;
            }
            match rng.below(5) {
                0 => hay.push_str(&needle),
                1 => hay.push_str(&needle[..cut]),
                2 => hay.push_str(&needle[..cut].to_ascii_uppercase()),
                // Shifts the next needle against the run before it.
                3 => hay.push_str(&first.repeat(1 + rng.below(3))),
                _ => {
                    let count = rng.below(20);
                    hay.push_str(&letters(&mut rng, count));
                }
            }
        }
        for ci in [false, true] {
            // Only ASCII needles fold in the literal engine.
            let needle = if ci { needle.replace(['é', 'É'], "B") } else { needle.clone() };
            let expected = naive_matches(hay.as_bytes(), needle.as_bytes(), ci);
            let re = Regex::with_options(&needle, ci, false).unwrap();
            let found: Vec<usize> = re.find_iter(&hay).map(|m| m.start()).collect();
            assert_eq!(found, expected, "ci={ci} needle={needle:?} hay={hay:?}");
        }
    }
}

#[test]
fn literal_search_work_is_linear_on_near_misses() {
    // Every position passes the two probe bytes and fails only at the last
    // one, so verifying each in turn costs text times needle.
    for ci in [false, true] {
        for (needle_len, text_len) in [(1_000, 100_000), (4_000, 400_000)] {
            let needle = "a".repeat(needle_len);
            let text = format!("{}b", "a".repeat(needle_len - 1)).repeat(text_len / needle_len);
            let re = Regex::with_options(&needle, ci, false).unwrap();
            let (found, work) = crate::test_cost::measure(|| re.find_iter(&text).count());
            assert_eq!(found, 0);
            let bound = 16 * (text_len + needle_len) as u64;
            assert!(work <= bound, "ci={ci} needle={needle_len}: {work} units, over {bound}");
        }
    }
}

#[test]
fn unanchored_scan_is_linear_on_failing_patterns() {
    // A per-start-position retry is quadratic here (~5e9 steps); a single pass is not.
    let text = "a".repeat(100_000);
    assert!(Regex::new("[^z]*z").unwrap().find_at(&text, 0).is_none());
    assert!(Regex::new(r"\w+@").unwrap().find_at(&text, 0).is_none());
}

/// Without the window over the whole text, so that a long one overflows.
fn sliding_scratch(prog: &compile::Prog) -> Scratch {
    Scratch::with_budgets(prog, super::backtrack::VISITED_BITS, 0)
}

#[test]
fn backtracker_overflow_falls_back_to_the_pikevm() {
    // ~1500 instructions leave the visited window ~1400 offsets wide, and the
    // attempt at 0 runs `[ab]*` across all 10,000 bytes.
    let re = Regex::new("[ab]*(?:c{0,250}){2}z").unwrap();
    let Engine::Nfa(prog) = &re.engine else { panic!("expected an NFA") };
    let text = format!("{}z", "ab".repeat(5_000));
    let mut scratch = sliding_scratch(prog);
    scratch.backtracker.prepare(prog, text.len());
    scratch.backtracker.reset(0);
    assert!(matches!(scratch.backtracker.run(prog, &text, 0), Err(super::backtrack::Overflow)));
    assert_eq!(prog.find_at(&text, 0, &mut scratch), Some((0, text.len())));
    assert_eq!(re.find_at(&text, 0).map(|m| m.range()), Some(0..text.len()));
    assert_eq!(re.find_iter(&text).count(), 1);
}

/// A run cut off by `Overflow` has marked states it never finished, so the
/// next search of a sliding window has to forget all of them.
#[test]
fn the_states_of_an_overflowed_run_are_forgotten() {
    let prog = nfa("(?:a|b)*z");
    let text = "ababababz";
    let mut scratch = Scratch::with_budgets(&prog, 4 * prog.insts.len(), 0);
    scratch.backtracker.prepare(&prog, text.len());
    scratch.backtracker.reset(0);
    assert!(scratch.backtracker.run(&prog, text, 0).is_err(), "the window no longer overflows");
    assert_eq!(prog.find_at(text, 0, &mut scratch), Some((0, text.len())));
}

#[test]
fn backtracker_agrees_with_the_pikevm_on_priority_cases() {
    let cases = [
        ("a|ab", "ab abab"),
        ("ab|a", "ab aab"),
        ("a+?b", "aaab"),
        ("(?:a|ab)(?:c|bcd)", "abcd"),
        ("(a*)*b", "aaab aaa"),
        ("x*", "xxaxx"),
        (r"\bfoo\B", "foo foox xfoo"),
        ("(?s)a.*?b", "a\nb ab"),
        ("^$", "\n\n"),
        // Greedy class loops that must give characters back.
        (r"\w+o", "foo boo xo"),
        ("[^,]*,x", "a,b,x,y"),
        (r"\w*é", "caféé x"),
        ("[a-z]+[a-z]", "ab a"),
        ("(?:[a-z]*)*q", "abc q"),
        (r"\S+\s", "日本語 x"),
    ];
    for (pattern, text) in cases {
        let prog = match Regex::new(pattern).unwrap().engine {
            Engine::Nfa(prog) => prog,
            Engine::Literal(_) => continue,
        };
        assert_eq!(all_matches(&prog, text), pike_matches(&prog, text), "{pattern} on {text:?}");
    }
}

#[test]
fn malformed_patterns_return_err() {
    for bad in ["(", "[abc", "a{5,2}", "*abc", "abc\\"] {
        assert!(Regex::new(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn case_variants_cover_every_char_with_the_same_fold() {
    let mut groups: std::collections::HashMap<char, Vec<char>> = std::collections::HashMap::new();
    for c in (0x80..=0x10FFFFu32).filter_map(char::from_u32) {
        groups.entry(super::syntax::fold(c)).or_default().push(c);
    }
    for members in groups.values().filter(|m| m.len() > 1) {
        for &c in members {
            let variants = super::syntax::case_variants(c);
            assert!(members.iter().all(|m| variants.contains(m)), "{c:?}: {variants:?} vs {members:?}");
        }
    }
}

#[test]
fn unicode_case_insensitive_alternation_uses_a_literal_prefilter() {
    let prog = nfa("(?i)tiếng|việt");
    let Prefilter::Literals { needles, .. } = &prog.prefilter else { panic!("{:?}", prog.prefilter) };
    assert!(needles.iter().all(|n| n.len() >= 4), "{needles:?}");
    assert_eq!(found("(?i)tiếng|việt", false, true, "TIẾNG tiẾng VIệT timestamp"), ["TIẾNG", "tiẾng", "VIệT"]);
    assert_eq!(found("(?i)σ", false, true, "Σσς"), ["Σ", "σ", "ς"]);
}

#[test]
fn required_literal_short_circuits_scans_without_it() {
    let prog = nfa("[^z]*z");
    assert_eq!(prog.required.as_ref().map(|f| f.needle().to_vec()), Some(b"z".to_vec()));
    assert!(nfa(r"ERR_\d+").required.is_none(), "the prefilter already looks for ERR_");
    let text = "a".repeat(1000);
    assert!(Regex::new("[^z]*z").unwrap().find_at(&text, 0).is_none());
    assert_eq!(found("[^z]*z", false, true, "abz cz"), ["abz", " cz"]);
    assert_eq!(found(r"\w+@example", false, true, "mail me@example x@example"), ["me@example", "x@example"]);
}

#[test]
fn newline_capability_is_exact() {
    let yes = |p: &str| Regex::new(p).unwrap().can_match_newline();
    for p in ["\\n", "[\\s\\S]", "\\s", "\\W", "\\D", "[^z]", "(?s).", "a|\\n", "[\\n]"] {
        assert!(yes(p), "{p:?} can match a newline");
    }
    for p in [".", "abc", "\\w+", "\\S", "[a-z]", "^x$", "\\bfoo\\b", "x\\z", "日本"] {
        assert!(!yes(p), "{p:?} cannot match a newline");
    }
    assert!(Regex::with_options("a\nb", false, false).unwrap().can_match_newline());
    assert!(!Regex::with_options("A.B", true, false).unwrap().can_match_newline());
}

#[test]
fn one_char_patterns_are_recognized() {
    let one = |p: &str| Regex::new(p).unwrap().matches_one_char();
    for p in ["\\s", "\\W", "\\D", "[^a]", "(?s).", "\\n", "[\\s\\S]", "(\\s)", "\\s{1}", ".", "x", "日", "(?i)é"] {
        assert!(one(p), "{p:?} matches exactly one char");
    }
    for p in [
        "\\s\\s", "(?s)..", "[\\s\\S]{3}", "\\s+", "\\s*", "\\s?", "\\b\\W", "\\W$", "^\\s", "\\s\\z", "a\\s+b", "\\b", "\\s|ab", "ab", "日本", "e\u{301}", "()",
    ] {
        assert!(!one(p), "{p:?} is not proven to match one char");
    }
    assert!(Regex::with_options("é", true, false).unwrap().matches_one_char());
    assert!(!Regex::with_options("\\s", true, false).unwrap().matches_one_char(), "a literal backslash and s");
}

/// A stack overflow aborts the whole process, so the pattern is compiled in a
/// second run of this binary, on a stack the size of the main thread's (the
/// find bar compiles there).
#[test]
fn deeply_nested_pattern_is_refused() {
    const CHILD: &str = "LITTY_REGEX_NESTING_CHILD";
    const DEPTH: usize = 20_000;
    if std::env::var_os(CHILD).is_some() {
        let pattern = format!("{}a{}", "(".repeat(DEPTH), ")".repeat(DEPTH));
        let thread = std::thread::Builder::new().stack_size(8 << 20).spawn(move || Regex::new(&pattern).is_err());
        assert!(thread.expect("spawn").join().expect("join"), "a pattern nested {DEPTH} deep was accepted");
        return;
    }
    let name = "terminal::regex_lite::tests::deeply_nested_pattern_is_refused";
    let out = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args([name, "--exact"])
        .env(CHILD, "1")
        .output()
        .expect("run the child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.contains("1 passed"), "child: {}\n{stdout}{}", out.status, String::from_utf8_lossy(&out.stderr));
}

/// `open` and `close` wrapped around `a`, `depth` groups deep.
fn nested(open: &str, close: &str, depth: usize) -> String {
    format!("{}a{}", open.repeat(depth), close.repeat(depth))
}

#[test]
fn group_nesting_stops_at_the_limit() {
    for open in ["(", "(?:", "(?i:"] {
        let accepted = Regex::new(&nested(open, ")", 250)).unwrap_or_else(|e| panic!("{open} 250 deep: {e}"));
        assert!(accepted.find_iter("a").next().is_some(), "{open} 250 deep matches");
        assert_eq!(Regex::new(&nested(open, ")", 251)).err(), Some("regex nested too deeply"), "{open} 251 deep");
    }
}

#[test]
fn only_open_groups_count_towards_the_nesting_limit() {
    let siblings = "(a)".repeat(251);
    let siblings = Regex::new(&siblings).expect("groups side by side");
    assert!(siblings.find_iter(&"a".repeat(251)).next().is_some());
    let flags = format!("{}a", "(?i)".repeat(251));
    assert!(Regex::new(&flags).expect("bare flags open no group").find_iter("A").next().is_some());
}

/// The parser, compiler, prefilter and `Drop` recurse per level. A 2 MB thread
/// is a quarter of the main thread's stack, and an overflow aborts this run.
#[test]
fn patterns_at_the_nesting_limit_fit_a_small_stack() {
    let shapes = [("(", ")"), ("(", ")*"), ("(", ")+"), ("(", "){1}"), ("(", "){0}"), ("(a", ")"), ("(", "b)"), ("(b|", ")"), ("(", "|b)"), ("(b|x", "){1}"), ("(x(?:b|", "){1}y){1}")];
    let thread = std::thread::Builder::new().stack_size(2 << 20).spawn(move || {
        for (open, close) in shapes {
            // The last shape opens two groups per repeat.
            let depth = 250 / open.matches('(').count();
            // Compiling, matching or refusing as too complex are all fine.
            if let Ok(re) = Regex::new(&nested(open, close, depth)) {
                re.find_iter("abxbxay").for_each(drop);
            }
        }
    });
    thread.expect("spawn").join().expect("join");
}

/// Each repeat copies the class and rescans all its members, so compile time
/// grows with class length times repeats: seconds for a pasted class, on the
/// main thread, at every find refresh.
#[test]
fn oversized_repeated_class_is_refused() {
    assert!(Regex::new("[a-zA-Z0-9_]{256}").is_ok());
    let pattern = format!("[{}]{{256}}", "!".repeat(4096));
    assert_eq!(Regex::new(&pattern).err(), Some("regex pattern too complex"));
}

/// A class of `members` single chars, `!` among them.
fn class_of(members: usize) -> String {
    format!("[{}]", "!".repeat(members))
}

#[track_caller]
fn assert_too_complex(pattern: &str) {
    assert_eq!(Regex::new(pattern).err(), Some("regex pattern too complex"));
}

#[test]
fn class_members_stop_at_the_limit() {
    // 64 members, 256 copies: 16,384, for a bounded and an open repeat.
    for repeat in ["{256}", "{0,256}", "{255,}"] {
        let at_limit = class_of(64) + repeat;
        assert!(Regex::new(&at_limit).is_ok(), "{repeat} at the limit");
        assert_too_complex(&(at_limit + "[a]"));
    }
}

#[test]
fn class_members_add_up_across_classes_and_branches() {
    let half = class_of(64) + "{128}";
    for joint in ["", "|"] {
        let at_limit = format!("{half}{joint}{half}");
        assert!(Regex::new(&at_limit).is_ok(), "joined by {joint:?}");
        assert_too_complex(&format!("{at_limit}{joint}[a]"));
    }
}

#[test]
fn class_under_a_zero_repeat_counts_once() {
    assert!(Regex::new(&(class_of(16_384) + "{0}")).is_ok());
    assert_too_complex(&(class_of(16_385) + "{0}"));
}

/// Ten levels of `{256}` multiply to 2^80, past `usize`.
#[test]
fn nested_repeats_overflowing_the_member_count_are_refused() {
    for repeat in ["{256}", "{256,}"] {
        let pattern = format!("{}[ab]{}", "(".repeat(10), format!("){repeat}").repeat(10));
        assert_too_complex(&pattern);
        assert_too_complex(&format!("{pattern}{pattern}|{pattern}"));
    }
}

#[test]
fn ordinary_class_patterns_are_accepted_and_match() {
    let long = "a".repeat(256);
    let cases = [
        ("[a-zA-Z0-9_]{256}", long.as_str()),
        (r"\w{256}", long.as_str()),
        (r"[\w.+-]+@[\w-]+\.[\w.]{2,}", "first.last+tag@mail-host.example.org"),
        ("[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}", "123e4567-e89b-12d3-a456-426614174000"),
    ];
    for (pattern, text) in cases {
        let re = Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"));
        assert_eq!(re.find_iter(text).next().map(|m| m.as_str()), Some(text), "{pattern}");
    }
}

/// The prefilter adds and multiplies the byte widths of nodes, also below a
/// `{0}`, where nothing bounds the repeats: nothing is emitted for them.
#[test]
fn widths_under_a_zero_repeat_do_not_overflow() {
    let levels = |repeat: &str, n: usize| format!("{}a{}", "(".repeat(n), format!("){repeat}").repeat(n));
    // 256^8 = 2^64, past `usize`, as a product.
    let product = format!("({}){{0}}b", levels("{256}", 8));
    // Two halves of 2^63 each, past `usize` as a sum.
    let half = format!("({}){{128}}", levels("{256}", 7));
    let sum = format!("({half}{half}){{0}}b");
    for pattern in [product, sum] {
        let re = Regex::new(&pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"));
        let found: Vec<_> = re.find_iter("aaab ab").map(|m| m.range()).collect();
        assert_eq!(found, [3..4, 6..7], "{pattern}");
    }
}

/// `count` non-ASCII chars with a gap after each, so no two of them merge.
fn spaced_chars(count: u32) -> impl Iterator<Item = char> {
    (0..count).map(|i| char::from_u32(0x4E00 + 2 * i).expect("a CJK ideograph"))
}

/// Matching one char against a class must not scan its members. Instructions
/// are counted too, so the lookup's steps are what a large class costs on top of
/// a one-member one. The lower bound fails a lookup that is not counted.
#[test]
fn class_membership_takes_logarithmic_time() {
    let large: String = spaced_chars(16_000).collect();
    let last = spaced_chars(16_000).last().expect("members");
    let text = "é".repeat(100) + &last.to_string();
    for (negated, ci) in [(false, false), (false, true), (true, false), (true, true)] {
        let cost = |members: &str| {
            let pattern = format!("[{}{members}]", if negated { "^" } else { "" });
            let re = Regex::with_options(&pattern, ci, true).expect("within the member limit");
            let (found, cost) = crate::test_cost::measure(|| re.find_iter(&text).count());
            assert_eq!(found, if negated { 100 } else { 1 }, "negated {negated}, ci {ci}");
            cost
        };
        let extra = cost(&large).saturating_sub(cost(&last.to_string()));
        // A binary search of 16,000 ranges takes 14 steps, one of a single
        // range 1, and each char is looked up in at most three case variants.
        assert!((101 * 10..101 * 100).contains(&extra), "{extra} extra steps for 101 chars, negated {negated}, ci {ci}");
    }
}

/// What `Class` must match: each member tried in turn, as written.
fn scan_matches(items: &[ClassItem], negated: bool, ci: bool, c: char) -> bool {
    let listed = |c: char| {
        items.iter().any(|item| match *item {
            ClassItem::Range(lo, hi) => (lo..=hi).contains(&c),
            ClassItem::Digit => c.is_ascii_digit(),
            ClassItem::NotDigit => !c.is_ascii_digit(),
            ClassItem::Word => is_word_char(c),
            ClassItem::NotWord => !is_word_char(c),
            ClassItem::Space => c.is_whitespace(),
            ClassItem::NotSpace => !c.is_whitespace(),
        })
    };
    (listed(c) || (ci && (listed(lower(c)) || listed(upper(c))))) != negated
}

/// Sorting and merging the ranges must not change what a class matches.
#[test]
fn merged_class_ranges_match_what_the_members_match() {
    use ClassItem::{Digit, NotSpace, NotWord, Range, Space, Word};
    let one = |c| Range(c, c);
    let classes: &[&[ClassItem]] = &[
        // Nested, and nested with the same start or end.
        &[Range('a', 'z'), one('c')],
        &[Range('é', 'ý'), one('ê')],
        &[one('é'), Range('é', 'ý'), one('ý')],
        // Overlapping, adjacent and duplicate, listed out of order.
        &[Range('è', 'þ'), Range('à', 'ð'), Range('h', 'z'), Range('a', 'm')],
        &[Range('ã', 'å'), Range('à', 'â'), Range('d', 'f'), Range('a', 'c')],
        &[Range('α', 'ω'), one('é'), Range('α', 'ω'), one('é')],
        // Around the surrogate gap and at the last char.
        &[Range('\u{E000}', '\u{E001}'), Range('\u{D7FE}', '\u{D7FF}')],
        &[Range('\u{D000}', '\u{F000}'), one('\u{D7FF}'), one('\u{E000}')],
        &[Range('\u{10FFF0}', char::MAX), one(char::MAX), one('\u{10FFF8}')],
        // Escapes among the ranges.
        &[Word, Range('é', 'ý'), Digit, Word],
        &[one('a'), NotWord, one('é')],
        &[Space, Range('\u{2000}', '\u{3000}'), one('\u{a0}')],
        &[NotSpace, one(' '), Range('\u{2028}', '\u{2029}')],
    ];
    for items in classes {
        for (negated, ci) in [(false, false), (false, true), (true, false), (true, true)] {
            let class = Class::new(items.to_vec(), negated, ci);
            let wrong = ('\0'..=char::MAX).find(|&c| class.matches(c) != scan_matches(items, negated, ci, c));
            assert_eq!(wrong, None, "{items:?}, negated {negated}, ci {ci}");
        }
    }
}

/// The find box compiles at every refresh, on the main thread, so a pasted
/// line must not cost its whole length each time.
#[test]
fn an_overlong_pattern_is_refused_in_every_mode() {
    const LIMIT: usize = 65_536;
    // Bare flags emit nothing, so only the length can refuse this one.
    let flags = "(?i)".repeat(LIMIT / 4 - 1) + "abcd";
    assert_eq!(flags.len(), LIMIT);
    assert!(Regex::new(&flags).is_ok(), "regex at the limit");
    let literal = "a".repeat(LIMIT);
    assert!(Regex::with_options(&literal, false, false).is_ok(), "literal at the limit");
    // The limit counts chars, not bytes.
    assert!(Regex::with_options(&"é".repeat(LIMIT), false, false).is_ok(), "two bytes a char");
    for regex_mode in [false, true] {
        for ci in [false, true] {
            for long in [literal.clone() + "a", "é".repeat(LIMIT + 1), "a".repeat(8 * LIMIT)] {
                let refused = Regex::with_options(&long, ci, regex_mode).err();
                assert_eq!(refused, Some("regex pattern too long"), "{} bytes, regex {regex_mode}, ci {ci}", long.len());
            }
        }
    }
    assert_eq!(Regex::new(&(flags + "a")).err(), Some("regex pattern too long"));
}

/// A random pattern of ordinary syntax.
fn random_pattern(r: &mut Rng, depth: usize) -> String {
    const ATOMS: [&str; 16] = ["a", "b", "ab", "é", "日", ".", "[ab]", "[^a]", r"\w", r"\d", r"\b", "^", "$", "[a-z]", r"\s", "(?:a|b)"];
    const REPEATS: [&str; 12] = ["", "", "", "", "*", "+", "?", "*?", "+?", "{2}", "{0,3}", "{1,}"];
    let mut out = String::new();
    for _ in 0..1 + r.below(4) {
        if depth > 0 && r.below(3) == 0 {
            out.push_str(&format!("({})", random_pattern(r, depth - 1)));
        } else {
            out.push_str(r.pick(&ATOMS));
        }
        out.push_str(r.pick(&REPEATS));
        if r.below(6) == 0 {
            out.push('|');
        }
    }
    out
}

/// Text in which those patterns match now and then.
fn random_text(r: &mut Rng, chars: usize) -> String {
    (0..chars).map(|_| *r.pick(&['a', 'a', 'b', 'é', '日', '1', ' ', '\n', 'x'])).collect()
}

#[test]
fn random_patterns_find_what_the_pikevm_finds() {
    let mut r = Rng::new(0x4E_6E37);
    let mut matched = 0;
    for _ in 0..rounds(3000) {
        let pattern = random_pattern(&mut r, 3);
        let Ok(re) = Regex::with_options(&pattern, r.below(2) == 0, true) else { continue };
        let Engine::Nfa(prog) = &re.engine else { continue };
        let text = random_text(&mut r, 40);
        // Without the prefilter, which a shared reference search could not catch out.
        let plain = unfiltered(prog);
        let slow = plain.find_pike(&text, 0, &mut Scratch::new(&plain));
        let fast = re.find_at(&text, 0).map(|m| (m.start(), m.end()));
        assert_eq!(fast, slow, "{pattern:?} on {text:?}");
        for m in re.find_iter(&text) {
            assert!(text.is_char_boundary(m.start()) && text.is_char_boundary(m.end()), "{pattern:?} on {text:?}");
        }
        matched += usize::from(fast.is_some());
    }
    assert!(matched > 0, "nothing matched: the generator is wrong");
}

#[test]
fn garbage_patterns_are_refused_or_searched() {
    let mut r = Rng::new(0x6A5BA6E);
    for _ in 0..rounds(5000) {
        let pattern: String = (0..r.below(12)).map(|_| *r.pick(&['(', ')', '[', ']', '{', '}', '*', '+', '?', '|', '\\', '^', '$', '-', ',', '1', '9', 'a', ':', 'é'])).collect();
        for regex_mode in [true, false] {
            if let Ok(re) = Regex::with_options(&pattern, true, regex_mode) {
                re.find_iter("a1é-(9)\\a").for_each(drop);
            }
        }
    }
}

/// One search visits each instruction at each character a bounded number of
/// times, whatever the pattern: retrying from every start would be quadratic.
#[test]
fn the_work_of_a_search_is_linear_in_the_text() {
    const CHARS: usize = 1500;
    let mut r = Rng::new(0xC057);
    // They end in a class: a required literal the text lacks would end the
    // search before it starts.
    const RETRYING: [&str; 5] = [r"\w+[@#]", "[^yz]*[yz]", "(a|b)*[yz]", "(a*)*[yz]", "(?:a|a)*[yz]"];
    let mut patterns: Vec<String> = RETRYING.map(String::from).into();
    patterns.extend((0..rounds(200)).map(|_| random_pattern(&mut r, 2)));
    for (i, pattern) in patterns.into_iter().enumerate() {
        let Ok(re) = Regex::new(&pattern) else { continue };
        let Engine::Nfa(prog) = &re.engine else { continue };
        let insts = prog.insts.len() as u64;
        if insts > 40 {
            continue;
        }
        for text in ["a".repeat(CHARS), random_text(&mut r, CHARS)] {
            let (_, cost) = crate::test_cost::measure(|| re.find_at(&text, 0).is_some());
            assert!(cost <= 8 * insts * (CHARS as u64 + 1), "{pattern:?}: {cost} steps for {insts} instructions");
            assert!(i >= RETRYING.len() || cost >= CHARS as u64, "{pattern:?} charged only {cost}");
        }
    }
}

/// The app lists every match with `find_iter`, so the whole walk has to be
/// linear too. Here each search stops near its match; the next test has those
/// that read far past it.
#[test]
fn the_work_of_listing_all_matches_grows_with_the_text() {
    const PATTERNS: [&str; 7] = [r"\w+[@#]", r"\w+", "[ab]", "(a|b)+", r"\d+|ab", "[^yz]*[yz]", r"\b\w+"];
    for pattern in PATTERNS {
        let prog = nfa(pattern);
        let re = Regex::new(pattern).unwrap();
        // Many matches, then one long run that ends in one or in none.
        for unit in ["ab1 @x#yz\n", "a"] {
            let cost = |units: usize| {
                let text = unit.repeat(units);
                crate::test_cost::measure(|| re.find_iter(&text).count()).1
            };
            let (once, twice) = (cost(600), cost(1200));
            let insts = prog.insts.len();
            // About 2 when linear, 4 when each search reads the rest of the text.
            assert!(once > 0 && twice <= 3 * once, "{pattern:?} on {unit:?} ({insts} instructions): {once} then {twice}");
        }
    }
}

/// RV-95: a higher-priority branch reads to the end of the run before each
/// short match is taken, so listing every match must not repeat that for each
/// of them.
#[test]
fn listing_all_matches_is_linear_when_an_earlier_branch_reads_ahead() {
    const PATTERNS: [&str; 9] = [r"\w*[@#]|a", r"\w*[@#]|", r"(?:\w*[@#])?", "[^@]*[@#]|a", ".*?[@#]|a", ".*[@#]|a", r"a(?:\w*[@#])?", r"a\w*[@#]|a", r"\w*?[@#]|a"];
    for pattern in PATTERNS {
        let re = Regex::new(pattern).unwrap();
        // One run, and words over many lines, which `[^@]` reads across.
        for unit in ["a", "a bad day\n"] {
            let cost = |units: usize| {
                let text = unit.repeat(units);
                let (found, cost) = crate::test_cost::measure(|| re.find_iter(&text).count());
                assert!(found >= units, "{pattern:?} on {unit:?}: {found} matches");
                cost
            };
            let (once, twice) = (cost(2_000 / unit.len()), cost(4_000 / unit.len()));
            // About 2 when linear, 4 when each search reads the rest of the text.
            assert!(once > 0 && twice <= 3 * once, "{pattern:?} on {unit:?}: {once} then {twice}");
        }
    }
}

/// A line longer than the sliding window still gets one window over all of
/// it, not a PikeVM pass to the end of the line for every match.
#[test]
fn a_line_past_the_sliding_window_is_listed_in_linear_work() {
    const CHARS: usize = 300_000;
    let pattern = r"\w*[@#]|a";
    let insts = nfa(pattern).insts.len();
    assert!(CHARS > super::backtrack::VISITED_BITS / insts, "the text fits the sliding window");
    let re = Regex::new(pattern).unwrap();
    let text = "a".repeat(CHARS);
    // A few matches are enough: without the window each costs a whole pass.
    let (found, cost) = crate::test_cost::measure(|| re.find_iter(&text).take(50).count());
    assert_eq!(found, 50);
    assert!(cost <= 8 * insts as u64 * (CHARS as u64 + 1), "{cost} steps for {insts} instructions");
}

/// `find_iter` as it would be if no search saw what an earlier one visited.
fn ranges_with_fresh_scratch(re: &Regex, text: &str) -> Vec<std::ops::Range<usize>> {
    let mut matches = re.find_iter(text);
    std::iter::from_fn(|| {
        matches.scratch = None;
        matches.next().map(|m| m.range())
    })
    .collect()
}

/// `find_iter` with a sliding window `width` offsets wide and no window over
/// the whole text.
fn ranges_with_window(re: &Regex, text: &str, width: usize) -> Vec<std::ops::Range<usize>> {
    let mut matches = re.find_iter(text);
    if let Engine::Nfa(prog) = &re.engine {
        matches.scratch = Some(Scratch::with_budgets(prog, width * prog.insts.len(), 0));
    }
    matches.map(|m| m.range()).collect()
}

/// `find_iter` with a job stack of at most `max_jobs`.
fn ranges_with_max_jobs(re: &Regex, text: &str, max_jobs: usize) -> Vec<std::ops::Range<usize>> {
    let mut matches = re.find_iter(text);
    if let Engine::Nfa(prog) = &re.engine {
        let mut scratch = Scratch::new(prog);
        scratch.backtracker.max_jobs = max_jobs;
        matches.scratch = Some(scratch);
    }
    matches.map(|m| m.range()).collect()
}

#[test]
fn keeping_visited_states_between_searches_changes_no_match() {
    let mut r = Rng::new(0x95_F1AD);
    let mut matched = 0;
    for _ in 0..rounds(3000) {
        // Half of them read ahead on a preferred branch before a shorter one.
        let pattern = match r.below(2) {
            0 => random_pattern(&mut r, 3),
            _ => format!("(?:{})*[x1]|{}", random_pattern(&mut r, 1), random_pattern(&mut r, 1)),
        };
        let Ok(re) = Regex::with_options(&pattern, r.below(2) == 0, true) else { continue };
        let text = random_text(&mut r, 40);
        let want = ranges_with_fresh_scratch(&re, &text);
        let got: Vec<_> = re.find_iter(&text).map(|m| m.range()).collect();
        assert_eq!(got, want, "{pattern:?} on {text:?}");
        // Narrow enough to slide, then to overflow.
        for width in [12, 2] {
            assert_eq!(ranges_with_window(&re, &text, width), want, "{pattern:?} on {text:?}, window of {width}");
        }
        // Few enough jobs to overflow, with the states of a whole-text window kept.
        for max_jobs in [1, 3] {
            assert_eq!(ranges_with_max_jobs(&re, &text, max_jobs), want, "{pattern:?} on {text:?}, {max_jobs} jobs");
        }
        matched += want.len();
    }
    assert!(matched > 0, "nothing matched: the generator is wrong");
}

/// The first search leaves the loop's state visited at offset 1, where the
/// second starts: kept, it would hide the empty match there and let `b` match.
#[test]
fn the_states_at_the_start_of_a_search_are_forgotten() {
    // The second pattern has rows wider than one word of the bitset.
    for pattern in ["a*|b", "a*|b|z{100}"] {
        let re = Regex::new(pattern).unwrap();
        let got: Vec<_> = re.find_iter("ab").map(|m| m.range()).collect();
        assert_eq!(got, [0..1, 2..2], "{pattern}");
    }
}

/// The same bound where the visited window is too small and the PikeVM takes over.
#[test]
fn the_work_of_the_pikevm_fallback_is_linear_in_the_text() {
    // ~1500 instructions leave the window ~1400 offsets wide.
    let prog = nfa("[ab]*(?:c{0,250}){2}z");
    let insts = prog.insts.len() as u64;
    let cost = |pairs: usize| {
        let text = format!("{}z", "ab".repeat(pairs));
        let mut scratch = sliding_scratch(&prog);
        scratch.backtracker.prepare(&prog, text.len());
        scratch.backtracker.reset(0);
        assert!(scratch.backtracker.run(&prog, &text, 0).is_err(), "the backtracker no longer overflows");
        let (found, whole) = crate::test_cost::measure(|| prog.find_at(&text, 0, &mut sliding_scratch(&prog)));
        assert_eq!(found, Some((0, text.len())));
        let mut scratch = Scratch::new(&prog);
        let (_, pike) = crate::test_cost::measure(|| prog.find_pike(&text, 0, &mut scratch));
        // At least one thread is stepped and one instruction added per character.
        assert!(pike >= 2 * pairs as u64 * 2, "the PikeVM charged only {pike}");
        assert!(whole >= pike, "{whole} for the search, {pike} for the PikeVM alone");
        assert!(whole <= 8 * insts * (text.len() as u64 + 1), "{whole} steps for {insts} instructions");
        whole
    };
    let (once, twice) = (cost(1_200), cost(2_400));
    assert!(twice <= 3 * once, "{once} then {twice}");
}

/// The matches of `find_iter` and the bytes its job stack reached.
fn matches_and_job_bytes(pattern: &str, text: &str) -> (Vec<std::ops::Range<usize>>, usize) {
    let re = Regex::new(pattern).unwrap();
    let mut matches = re.find_iter(text);
    let found = matches.by_ref().map(|m| m.range()).collect();
    let bytes = matches.scratch.as_ref().map_or(0, |s| s.backtracker.job_bytes());
    (found, bytes)
}

/// RV-103: a greedy loop over one char keeps one job for all its exits, not
/// one per char of the text.
#[test]
fn a_loop_over_one_char_needs_a_few_jobs_whatever_the_text() {
    const PATTERNS: [&str; 7] = [r#"[^"]*"#, ".*", "(?s).*", "a*|é*", "é*", r"\w*[@#]|.+", "(?i)A*"];
    for pattern in PATTERNS {
        for unit in ["a", "é"] {
            let (found, bytes) = matches_and_job_bytes(pattern, &unit.repeat(100_000));
            assert!(!found.is_empty(), "{pattern:?} on {unit:?}");
            assert!(bytes <= 4096, "{pattern:?} on {unit:?}: {bytes} bytes of jobs");
        }
    }
}

/// RV-103: at the budget, a longer loop body drops the jobs that the next char
/// rejects and those under a straight way to a match, and so goes on.
#[test]
fn a_full_job_stack_drops_the_jobs_that_cannot_run() {
    const PATTERNS: [&str; 5] = [r#"(?:[^"]|x)*"#, "(a|é)*", "(?:ab)*|.", r"(a|b)*[@#]|.+", r"(?:\w+\s)*[@#]|.+"];
    for pattern in PATTERNS {
        let prog = nfa(pattern);
        for unit in ["ab", "é ", "word "] {
            let text = unit.repeat(1_000);
            let mut scratch = Scratch::new(&prog);
            scratch.backtracker.max_jobs = 64;
            scratch.backtracker.prepare(&prog, text.len());
            let found = scratch.backtracker.run(&prog, &text, 0).ok().flatten();
            assert!(found.is_some(), "{pattern:?} on {unit:?} ran out of jobs");
            assert!(scratch.backtracker.job_bytes() <= 4096, "{pattern:?} on {unit:?}");
        }
    }
}

/// The first search runs out of jobs. What it visited has to stay, or each
/// later one would read as far again before the PikeVM takes over.
#[test]
fn a_search_that_ran_out_of_jobs_keeps_what_it_visited() {
    const CHARS: usize = 1_200_000;
    let pattern = r"(?:ab)*a[@#]|a";
    let prog = nfa(pattern);
    let text = "ab".repeat(CHARS / 2);
    let mut scratch = Scratch::new(&prog);
    scratch.backtracker.prepare(&prog, text.len());
    assert!(scratch.backtracker.run(&prog, &text, 0).is_err(), "the job stack no longer overflows");
    let re = Regex::new(pattern).unwrap();
    let insts = prog.insts.len() as u64;
    let (found, cost) = crate::test_cost::measure(|| re.find_iter(&text).take(50).count());
    assert_eq!(found, 50);
    assert!(cost <= 8 * insts * (CHARS as u64 + 1), "{cost} steps for {insts} instructions");
}

/// Where the exit may go on, the stack has a budget, past which the PikeVM
/// takes over.
#[test]
fn the_job_stack_stays_within_its_budget() {
    const CHARS: usize = 1_200_000;
    let text = "ab".repeat(CHARS / 2);
    for pattern in ["(?:ab)*(?:a!)?", "(a|b)*(?:a!)?", "(?:a*b)*(?:a!)?"] {
        let (found, bytes) = matches_and_job_bytes(pattern, &text);
        assert_eq!(found, std::slice::from_ref(&(0..CHARS)), "{pattern:?}");
        assert!(bytes <= 16 << 20, "{pattern:?}: {bytes} bytes of jobs");
    }
}

/// The steps of listing every match with a job stack of 64, on `units` copies
/// of `unit`.
fn listing_cost_with_a_small_job_stack(pattern: &str, unit: &str, units: usize) -> u64 {
    let prog = nfa(pattern);
    let re = Regex::new(pattern).unwrap();
    let text = unit.repeat(units);
    let mut scratch = Scratch::new(&prog);
    scratch.backtracker.max_jobs = 64;
    let mut matches = re.find_iter(&text);
    matches.scratch = Some(scratch);
    let (found, cost) = crate::test_cost::measure(|| matches.count());
    assert!(found >= units, "{pattern:?}: {found} matches");
    cost
}

/// RV-103: the PikeVM reads far past the match it returns when the job stack
/// overflows, so what it saw there has to stay, or each later overflow reads
/// the same text again.
#[test]
fn listing_all_matches_stays_linear_when_the_job_stack_overflows() {
    const CASES: [(&str, &str); 5] = [
        (r"(?:ab)*a[@#]|a", "ab"),
        (r"(?:a?a?a?a?)*[@#]|a", "a"),
        (r"(?:\w?\s?)*:|\w+", "some words here\n"),
        (r"(\w+\s+)*\w+:|\w+", "some words here\n"),
        // Each search starts in another phase of the loop.
        (r"(?:aaa)*[@#]|a", "a"),
    ];
    for (pattern, unit) in CASES {
        let cost = |chars: usize| listing_cost_with_a_small_job_stack(pattern, unit, chars / unit.len());
        let (once, twice) = (cost(2_000), cost(4_000));
        // About 2 when linear, 4 when the overflows read the rest of the text.
        assert!(once > 0 && twice <= 3 * once, "{pattern:?}: {once} then {twice}");
    }
}
