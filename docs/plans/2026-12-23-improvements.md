# Backlog Improvements (RV-50 to RV-54) Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [x]`.

**Goal:** close group 13 "Improvements" of `docs/plans/2026-12-22-project-review-backlog.md`: docs that are tested against the config parser, config problems shown in the window, fuzz and cost tests for the image, VT and regex parsers, a progress window for updates on Linux, and an honest Unicode claim.
**Architecture:** no new layer or dependency. RV-51 adds one per-window state (`src/app/config_notice.rs`) and one overlay builder (`src/render/renderer/ui/config_notice.rs`), modelled on the resize label and the inspector. RV-52 adds two test-only root modules (`test_rng`, `test_cost`). RV-53 gives the empty Linux twin of the macOS progress window a `zenity --progress` body.
**Tech Stack:** Rust 2024, std only. zenity at runtime on Linux (already recommended by the packages).
**Branch:** one branch and one PR per item, each from the latest `origin/main`, each in its own worktree:

| Item | Branch | Tasks |
| --- | --- | --- |
| RV-54 | `docs/unicode-claim` | 1 |
| RV-50 (and RV-13) | `test/config-docs` | 2 |
| RV-51 | `feat/config-problems-box` | 3, 4, 5 |
| RV-53 | `feat/linux-update-progress` | 6 |
| RV-52 | `test/parser-fuzz` | 7, 8, 9 |
| this plan | `docs/improvements-plan` | 10 |

**Plan review:** Approved, round 2, with one last fix applied as the reviewer wrote it (the `COMPOSES` counter in Task 7); rejected: none

## Confirmed Requirements

- Scope is group 13 of the backlog, RV-50 to RV-54 ("làm tất cả các mục cải tiến", user, 2026-12-23).
- RV-51: a box drawn inside the window, with the line number and reason of the first few problems, closed by a key press. It does not block typing. It applies at start and at a config reload, and each set of problems is shown once (user, 2026-12-23).
- One PR per item; the user merges (user, 2026-12-23). This allows commits, pushes of these branches and opening these PRs; nothing else is pushed.
- After the work is done, a QA run checks every item end to end (user, 2026-12-23).

## Decision Log

- RV-51 box in the window instead of a modal dialog or a system notification → not posted: the project has no ticket for it; recorded here and in the PR description.

## Scope Map

Invariant RV-50: whatever `docs/guide/configuration.md` says about a key is what `Config::parse` does.

- Reference table: key, accepted values, default → in (Task 2)
- Example block, commented settings included → in (Task 2)
- `bell-audio-path` default and `bell-features = system` on Linux (RV-13) → in (Task 2; the test cannot pass without the first)
- The four accepted and ignored Ghostty keys → in (Task 2, one sentence on the page; part of RV-14)
- `ini` blocks of `ai-assistant.md`, `keybinding-actions.md`, `shortcuts.md` → in (Task 2)
- `TEMPLATE` in `src/config.rs`, its commented settings → in (Task 2)
- Renderer defaults described in prose ("Default blue") → out (follow-up: the config only holds "unset"; the colours live in the shader)
- Values clamped silently (`window-width`, `background-opacity`, …) and `font-size` outside 6..72 → out (RV-33 covers the reload; clamping is existing behaviour)
- The rest of RV-14 (CLI guide, Ctrl+Cmd+F, shadowed shell keys) → out (backlog item of its own)

Invariant RV-51: a config line Litty skipped is visible in a window, once per set of problems.

- First window, new window, native tab, torn-off tab, activation window → in (Task 5: all go through `build_window`)
- Reload by shortcut, by focus after a file change, by a light/dark switch → in (Task 5: all go through `reload_config`)
- A reload that only adds a bad line (`new == old` returns early) → in (Task 5: problems are stored before that return)
- An unreadable config file → in (Task 3: `load_from` reports it like a line)
- `load_quiet` (cache warm-up) → none: the first window's own load reports the same problems
- Windowless update check (`src/app/user_event.rs:122`) → out (no window to draw in; stderr stays)
- AI provider settings read at query time (`src/ai/mod.rs`) → out (already answered in the terminal by `yo`)
- `keybind` lines refused by the keymap → in (they are `Config::parse` errors)

Invariant RV-52: no input makes a parser panic, and the work stays proportional to the input and to the image size.

- Kitty commands, chunks, frames, compose, deletes → in (Task 7)
- Sixel, PNG and zlib → in (Task 7)
- VT stream with large parameters and resizes → in (Task 9)
- Regex compile and search → in (Task 8)
- Cost of REP (RV-72), of a large non-ASCII class (RV-82) and of OSC 4 (RV-06) → out (known open items; a bound would fail until they are fixed)
- Prefilter overflow at eight nested `{256}` (RV-71) → out (open item; the pattern generator stops at depth 3)
- JSON → none: `MAX_JSON_DEPTH` has tests already

Invariant RV-53: while an update is checked for or installed, Linux shows a window that says so.

- Check from the action, windowless check, install → in (Task 6: all call `show_progress_dialog`)
- Startup background check → out (silent by design on both platforms)
- `litty +update` → none: prints its steps
- Download percentage → out (macOS shows none either; the updater reports one final event)

Invariant RV-54: the docs do not promise script support Litty lacks.

- `README.md:30`, `docs/guide/features.md:19` → in (Task 1)
- Shaping itself (ISSUE-033) → out (user decision 2026-12-03: parked until a user reports it)

## Impact Map

- `Renderer::render_panes` gets one more argument → only caller `src/app/window.rs:623` → intended (Task 5)
- `Config::load` keeps its signature and stderr output → callers in `src/app/user_event.rs` unchanged; `src/app/window.rs:61,105,511` move to `load_with_problems` → same stderr lines (Task 3 test)
- `platform::show_progress_dialog` / `close_progress_dialog` (Linux) do something now → `src/app/actions.rs:77`, `src/app/mod.rs:475`, `src/app/user_event.rs:129,150` → intended (Task 6)
- `Rng` moves out of `ascii_run_tests.rs` → same algorithm and seeds, so the same streams (Task 7)
- Test-only charges in parser loops → `#[cfg(test)]`, release code unchanged (Task 7, 8)

## Existing Data & States

- A user's config with problems that were silent until now → the box appears once at the next start (Task 5)
- Two windows open at a reload → only the focused one shows the box (Task 5 test `the_last_focused_window_shows_the_box`)
- The same problems after another new window or reload → not shown again (Task 3 test)
- Problems fixed, then broken again → box removed, then shown again (Task 3 test)
- A window too small for the box → nothing drawn, no key closes it, it appears when the window grows (Task 4 test, Task 3 test)
- An update dialog open while Litty quits → zenity closes when its stdin closes (`--auto-close`; QA)
- zenity missing → one desktop notification with the same text (Task 6 test)

## Global Constraints

- Project rules: `CLAUDE.md`; global rules: `~/.claude/CLAUDE.md`. No new dependency.
- Zero heap allocation per frame while the box is shown; `Cell` untouched; no grid lock held while drawing the box.
- Both targets compile. Linux check on this Mac: `TC=$(rustup run 1.100.1 rustc --print sysroot); RUSTC=$TC/bin/rustc $TC/bin/cargo check --offline --target x86_64-unknown-linux-gnu --all-targets`.
- Before each commit: `cargo check`, the Linux check, `cargo test` (outside the sandbox: PTY tests), `cargo clippy --all-targets -- -D warnings`, `git diff --check`.
- Linux runs on this Mac: Podman machine `litty-ci` (arm64), image `localhost/litty-linux:latest`, and `localhost/litty-linux-qa:latest` with zenity 4.1.90 and libnotify for QA. Mount the worktree at `/src` and set `CARGO_TARGET_DIR` to a path inside the container. RV-75 (clippy) and RV-76 (two render tests) fail there on arm64 already.
- Tests use no wall clock, no sleep and no network. Fuzz tests are seeded; each adds under 3 seconds to a debug `cargo test` (the CI job is limited to 8 minutes).
- A fuzz test that finds a panic: fix it in the same PR, as its own commit with a regression test, when the fix is one function; otherwise stop and report to the orchestrator.
- Commits: Conventional Commits, signed, sole author, no co-author trailer. Commit per task on the item's branch.

## Technical Defaults

- RV-50: the docs are corrected, not the parser: inline comments in the example move to their own lines, since "comments are only valid on their own line" is documented syntax and changing it would change the config format.
- RV-50: the parser's key list is read from the match arms in `src/config.rs` — a separate list could drift; `layering_tests.rs` already scans sources.
- RV-51: at most 5 problems are listed, then "… and N more"; the box is centred, so it covers neither a prompt at the top nor one at the bottom; a modifier pressed alone or a key still held (the reload shortcut) does not close it; the key still reaches the program.
- RV-52: seeded tests in the crate instead of `cargo-fuzz`, which needs a nightly toolchain, a library target and a new dependency. `LITTY_FUZZ_ITERS` runs them longer, as the existing one does.
- RV-52: cost is counted in units of work, not in time.
- RV-53: zenity, as every other Linux dialog; the process is killed to close the window, since closing stdin alone depends on the zenity version.

## Risks & Rollback

- The box could hide output → centred, closed by any key, shown once per set → revert the RV-51 PR; no persisted data or format changes.
- `zenity --progress` reads its text as markup, and refuses non-ASCII arguments without a UTF-8 locale (both seen with zenity 4.1.90, 2026-12-23; SIGKILL and the end of stdin both close it) → text is escaped and the ellipsis spelled out (Task 6 test) → revert the RV-53 PR.
- Fuzz tests could slow CI → rounds are bounded and measured in Task 9 → lower the default rounds.
- Linux windows are checked in a container only, not on a real desktop → stated in the PR.

---

### Task 1: State the limit of Unicode support (RV-54)

Type: docs · Branch: `docs/unicode-claim`
Files: `README.md:30`, `docs/guide/features.md:19`
Interfaces: none
RED: n/a — no executable behavior, checked by diff review and a link check.

- [x] In `README.md:30` replace `Sixel and full Unicode support.` with:

```markdown
Sixel, and Unicode text: color emoji, double-width CJK, combining marks, right-to-left Hebrew and Arabic. Devanagari and other scripts that need complex shaping are [not supported yet](docs/guide/features.md#terminal-features-known-limits).
```

- [x] In `docs/guide/features.md`, after the bullet at line 19, add a bullet (and give it the anchor used above; adjust the anchor in the README to the one the file really has):

```markdown
- <a id="terminal-features-known-limits"></a>**Known limit, complex scripts:** Devanagari and similar scripts are drawn one character at a time, not shaped: vowel signs can appear on the wrong side of their consonant or be missing (`कि`, `नमस्ते`). Some stacks of several marks on one Latin letter lose a mark (`x̧̌`); Vietnamese is not affected.
```

- [x] Check: `grep -rn "full Unicode" README.md docs/guide` prints nothing, and the README link target `id="terminal-features-known-limits"` exists in `features.md`.
- [x] `git diff --check`; `git add README.md docs/guide/features.md`; `git commit -m "docs: state which scripts are not shaped"`.

### Task 2: Test the configuration page against the parser (RV-50, RV-13)

Type: feature (test and docs) · Test level: unit, the page itself is the fixture · Branch: `test/config-docs`
Files: `src/config.rs` (tests module, from line 1104; `TEMPLATE` only if a test shows it wrong), `docs/guide/configuration.md`
Interfaces: Consumes `Config::parse(&str) -> (Config, Vec<String>)`, `TEMPLATE`. Produces nothing for other tasks.

- [x] Replace the test `documented_confirm_close_surface_values_parse` (the new tests cover it) with:

```rust
    const GUIDE: &str = include_str!("../docs/guide/configuration.md");

    /// A row of the reference table: key, accepted values and default cells.
    struct DocRow {
        key: &'static str,
        accepted: &'static str,
        default: &'static str,
    }

    fn doc_rows() -> Vec<DocRow> {
        let rows: Vec<DocRow> = GUIDE
            .lines()
            .skip_while(|l| !l.starts_with("| Category |"))
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .map(|line| {
                let cells: Vec<&str> = line.split('|').map(str::trim).collect();
                assert_eq!(cells.len(), 7, "a `|` inside a cell breaks the table: {line}");
                DocRow { key: ticked(cells[2]).next().expect("a key"), accepted: cells[3], default: cells[4] }
            })
            .collect();
        assert!(rows.len() > 40, "found only {} rows", rows.len());
        rows
    }

    /// The texts between backticks.
    fn ticked(cell: &'static str) -> impl Iterator<Item = &'static str> {
        cell.split('`').skip(1).step_by(2)
    }

    /// A documented value as it could stand in a config file: placeholders get
    /// an example value, `None` when the text names no value.
    fn sample(key: &str, value: &'static str) -> Option<String> {
        Some(match (key, value) {
            (_, "#rrggbb") => "#102030".into(),
            ("palette", "N=color") => "1=#ff0000".into(),
            ("theme", "light:X,dark:Y") => "light:Dracula,dark:Dracula".into(),
            ("window-padding-x", "left,right") | ("window-padding-y", "top,bottom") => "4,6".into(),
            ("mouse-scroll-multiplier", "precision:P,discrete:D") => "precision:1,discrete:3".into(),
            ("shell-integration-features", "no-*") => "no-cursor".into(),
            ("keybind", "trigger=action") => "cmd+t=new_tab".into(),
            ("keybind", "trigger=text:<val>") => "ctrl+shift+h=text:hello".into(),
            ("keybind", "unbind") => "cmd+d=unbind".into(),
            _ => value.into(),
        })
    }

    #[test]
    fn documented_values_are_accepted() {
        let mut errors = Vec::new();
        for row in doc_rows() {
            for value in ticked(row.accepted).filter_map(|v| sample(row.key, v)) {
                errors.extend(Config::parse(&format!("{} = {value}\n", row.key)).1);
            }
        }
        assert!(errors.is_empty(), "{errors:#?}");
    }

    #[test]
    fn documented_defaults_are_the_defaults() {
        // What the page may say in words for a setting whose default is "unset".
        const UNSET: [&str; 9] = [
            "None", "`None` (auto)", "`None`", "Shell CWD / Title", "System monospace", "Default 16-color",
            "Default blue", "Default light", "Background",
        ];
        let mut wrong = Vec::new();
        for row in doc_rows() {
            let unset = UNSET.contains(&row.default)
                || (row.key, row.default) == ("cursor-color", "`foreground`")
                || (row.key, row.default) == ("cursor-style-blink", "Unset (app-set)")
                || (row.key, row.default) == ("keybind", "Defaults");
            let value = if unset { Some("") } else { ticked(row.default).next() };
            let Some(value) = value else {
                wrong.push(format!("{}: `{}` names no default", row.key, row.default));
                continue;
            };
            let (parsed, errors) = Config::parse(&format!("{} = {value}\n", row.key));
            let mut default = Config { font_size: DEFAULT_FONT_PT, ..Config::default() };
            let parsed = Config { font_size: if row.key == "font-size" { parsed.font_size } else { DEFAULT_FONT_PT }, ..parsed };
            if row.key == "scrollback-limit" {
                // Unset means the grid's own default, which a grid test pins to this value.
                default.scrollback_limit = Some(10_000_000);
            }
            if !errors.is_empty() || parsed != default {
                wrong.push(format!("{}: documented default `{}` is not the default {errors:?}", row.key, row.default));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The keys `Config::set` matches on, read from this file.
    fn parser_keys() -> Vec<&'static str> {
        let source = include_str!("config.rs");
        let body = source.split_once("fn set(&mut self, key: &str").expect("Config::set").1;
        let body = body.split_once("Err(\"unknown option\".into())").expect("last arm").0;
        // Arms of the outer match are indented by 12 spaces; `|` continues one.
        let keys: Vec<&str> = body
            .lines()
            .filter(|l| l.starts_with("            \"") || l.starts_with("            | \""))
            .flat_map(|l| l.split("=>").next().unwrap_or(l).split('"').skip(1).step_by(2))
            .collect();
        assert!(keys.contains(&"font-size") && keys.contains(&"alpha-blending"), "{keys:?}");
        keys
    }

    #[test]
    fn every_key_is_documented() {
        // Only refused with an explanation, so there is nothing to document.
        const REMOVED: [&str; 1] = ["quick-terminal-autohide"];
        let missing: Vec<&str> = parser_keys()
            .into_iter()
            .filter(|key| !REMOVED.contains(key) && !GUIDE.contains(&format!("`{key}`")))
            .collect();
        assert!(missing.is_empty(), "not in docs/guide/configuration.md: {missing:?}");
    }

    /// The setting on a line, commented out or not; `None` for prose.
    fn setting(line: &str) -> Option<&str> {
        let line = line.trim_start_matches(['#', ' ']);
        let key = line.split_once('=')?.0.trim_end();
        (!key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')).then_some(line)
    }

    /// Every setting of an example must be accepted, also once a reader
    /// uncomments it, and must not carry a comment behind its value: that
    /// would become part of the value.
    #[track_caller]
    fn check_example(name: &str, text: &str) {
        let settings: Vec<&str> = text.lines().filter_map(setting).collect();
        assert!(!settings.is_empty(), "{name}: no setting found");
        let mut wrong = Config::parse(&settings.join("\n")).1;
        wrong.extend(settings.iter().filter(|s| s.contains(" #") && !s.contains("= #")).map(|s| format!("comment behind a value: {s}")));
        assert!(wrong.is_empty(), "{name}: {wrong:#?}");
    }

    fn code_blocks(page: &'static str) -> impl Iterator<Item = &'static str> {
        page.split("```").skip(1).step_by(2).filter(|b| b.starts_with("ini\n") || b.contains("\nkeybind = "))
    }

    #[test]
    fn documented_examples_are_accepted() {
        check_example("template", TEMPLATE);
        for (name, page) in [
            ("configuration.md", GUIDE),
            ("ai-assistant.md", include_str!("../docs/guide/ai-assistant.md")),
            ("keybinding-actions.md", include_str!("../docs/guide/keybinding-actions.md")),
            ("shortcuts.md", include_str!("../docs/guide/shortcuts.md")),
        ] {
            assert!(code_blocks(page).count() > 0, "{name}: no example found");
            code_blocks(page).for_each(|block| check_example(name, block));
        }
    }
```

  Notes for the implementer: a value such as `background = #121316   # dark` must be caught too; if the `"= #"` exemption lets it through, compare only the text after the value's first token. In `keybinding-actions.md` the line `# Syntax: keybind = <modifiers>…` is prose: its key contains a space and is skipped.
- [x] Run `cargo test --bin litty config::tests::documented` and `config::tests::every_key`: expect FAIL. `documented_examples_are_accepted`: the four active quoted values with a comment behind them (lines 90, 98, 130, 131) and the commented settings with one (12 parse errors in all). `documented_defaults_are_the_defaults`: `bell-audio-path`, `adjust-cell-width`, `adjust-cell-height`. `every_key_is_documented`: `link-url`, `adjust-cursor-thickness`, `window-inherit-working-directory`, `alpha-blending`. `documented_values_are_accepted` passes at once: prove it can fail by changing `allow` to `allowed` in the `clipboard-write` row, run, and restore.
- [x] Correct `docs/guide/configuration.md`: in the example, move each comment behind a value to its own line above it (same words); `adjust-cell-width` and `adjust-cell-height`: default `` `None` `` (`0` is an adjustment by 0 px, not the default); `bell-audio-path`: default `` `None` ``, description "Sound file for `bell-features = audio`; without it `audio` is silent"; `bell-features`: add "`system` plays the macOS alert sound (no-op on Linux), `audio` plays `bell-audio-path`"; under the table add: "`link-url`, `adjust-cursor-thickness`, `window-inherit-working-directory` and `alpha-blending` are accepted so that a Ghostty config loads without errors, but have no effect."
- [x] Run the same tests: expect PASS. Then the full verification list.
- [x] `git add src/config.rs docs/guide/configuration.md`; `git commit -m "test(config): check the configuration page against the parser"`.

### Task 3: Collect config problems for the window (RV-51)

Type: feature · Test level: unit, and integration for the file read (real temp file) · Branch: `feat/config-problems-box`
Files: `src/config.rs:273-301` and its tests; create `src/app/config_notice.rs`; `src/app/mod.rs:20` (`mod config_notice;`)
Interfaces: Produces
`Config::load_with_problems() -> (Config, Vec<String>)`;
`ConfigNotice::{show(&mut self, &[String]), clear(&mut self) -> bool, lines(&self) -> &[String], mark_drawn(&mut self), close_on_typing(&mut self) -> bool}`;
`ShownProblems::changed(&mut self, &[String]) -> bool`; `types_text(&Ime) -> bool`; `is_typing(&KeyInput) -> bool`.

- [x] Failing test in `src/config.rs`:

```rust
    #[test]
    fn problems_for_the_window_leave_out_the_path_that_stderr_names() {
        let path = std::env::temp_dir().join(format!("litty-config-problems-{}.conf", std::process::id()));
        std::fs::write(&path, "font-size = 15\nnot a setting\nbogus = 1\n").unwrap();
        let mut printed = Vec::new();
        let (cfg, problems) = Config::load_with_problems_from(&path, |p| printed.push(p.to_owned()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(cfg.font_size, 15.0);
        assert_eq!(problems, ["line 2: expected `key = value`, got `not a setting`", "line 3: bogus: unknown option"]);
        let prefix = format!("config {}: ", path.display());
        assert_eq!(printed, problems.iter().map(|p| format!("{prefix}{p}")).collect::<Vec<_>>());
    }

    #[test]
    fn an_unreadable_config_is_a_problem_too() {
        // A directory cannot be read as text, whoever runs the test.
        let (cfg, problems) = Config::load_with_problems_from(&std::env::temp_dir(), |_| {});
        assert_eq!(cfg, Config::default());
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("cannot read config "), "{problems:?}");
    }
```

- [x] Failing tests at the end of the new `src/app/config_notice.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Key, KeyLocation, NamedKey, PhysicalKey};

    fn problems(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("line {i}: bogus: unknown option")).collect()
    }

    #[test]
    fn the_box_lists_the_first_problems_and_counts_the_rest() {
        let mut notice = ConfigNotice::default();
        notice.show(&problems(1));
        assert_eq!(notice.lines(), ["1 config problem", "line 1: bogus: unknown option", "Press any key to close"]);
        notice.show(&problems(5));
        assert_eq!(notice.lines().len(), 7, "five fit without a count: {:?}", notice.lines());
        notice.show(&problems(7));
        assert_eq!(notice.lines()[0], "7 config problems");
        assert_eq!(notice.lines()[5], "line 5: bogus: unknown option");
        assert_eq!(notice.lines()[6..], ["… and 2 more", "Press any key to close"]);
    }

    #[test]
    fn control_characters_of_a_config_line_are_not_drawn() {
        let mut notice = ConfigNotice::default();
        notice.show(&["line 1: got `a\u{1b}[31mb\tc`".to_string()]);
        assert_eq!(notice.lines()[1], "line 1: got `a\u{fffd}[31mb\u{fffd}c`");
    }

    #[test]
    fn a_key_closes_the_box_only_once_it_was_drawn() {
        let mut notice = ConfigNotice::default();
        assert!(!notice.close_on_typing(), "nothing to close");
        notice.show(&problems(1));
        assert!(!notice.close_on_typing(), "not drawn yet");
        assert_eq!(notice.lines().len(), 3);
        notice.mark_drawn();
        assert!(notice.close_on_typing());
        assert!(notice.lines().is_empty());
        assert!(!notice.close_on_typing(), "already closed");
    }

    #[test]
    fn new_problems_need_to_be_drawn_again_before_a_key_closes_them() {
        let mut notice = ConfigNotice::default();
        notice.show(&problems(1));
        notice.mark_drawn();
        notice.show(&problems(2));
        assert!(!notice.close_on_typing());
    }

    #[test]
    fn no_problems_leave_no_box() {
        let mut notice = ConfigNotice::default();
        assert!(!notice.clear());
        notice.show(&problems(1));
        assert!(notice.clear(), "there was a box to remove");
        notice.show(&[]);
        assert!(notice.lines().is_empty());
    }

    #[test]
    fn a_set_of_problems_is_shown_once_until_it_changes() {
        let mut shown = ShownProblems::default();
        assert!(!shown.changed(&[]), "a clean config at start");
        assert!(shown.changed(&problems(1)));
        assert!(!shown.changed(&problems(1)), "another window, or a reload");
        assert!(shown.changed(&problems(2)));
        assert!(shown.changed(&[]), "fixed: the box goes away");
        assert!(shown.changed(&problems(2)), "broken again");
    }

    #[test]
    fn only_a_fresh_press_of_a_key_counts_as_typing() {
        let key = |logical: Key, pressed, repeat| KeyInput {
            unshifted: logical.clone(),
            logical,
            physical: PhysicalKey::Unidentified(0),
            location: KeyLocation::Standard,
            text: None,
            pressed,
            repeat,
            composed: false,
        };
        let comma = || Key::Character(",".into());
        assert!(is_typing(&key(comma(), true, false)));
        assert!(!is_typing(&key(comma(), false, false)), "released");
        assert!(!is_typing(&key(comma(), true, true)), "the reload shortcut still held must not close what it opened");
        assert!(!is_typing(&key(Key::Named(NamedKey::Super), true, false)), "a modifier on its own");
    }

    #[test]
    fn composed_input_counts_as_typing() {
        assert!(types_text(&Ime::Preedit("a".into())));
        assert!(types_text(&Ime::Commit("á".into())));
        assert!(types_text(&Ime::Accept));
        assert!(!types_text(&Ime::Preedit(String::new())), "sent when the input method resets");
        assert!(!types_text(&Ime::Enabled) && !types_text(&Ime::Disabled), "sent on a focus change");
    }
}
```

- [x] Run `cargo test --bin litty config_notice` and `cargo test --bin litty config::tests`: expect a compile error (the items do not exist).
- [x] Implement in `src/config.rs`, after `load`:

```rust
    /// [`Config::load`] that also returns the problems, for the box in the
    /// window. They leave out the file's path, which stderr names on each line.
    pub fn load_with_problems() -> (Config, Vec<String>) {
        Config::load_with_problems_from(&active_config_path(), |problem| eprintln!("litty: {problem}"))
    }

    fn load_with_problems_from(path: &Path, mut print: impl FnMut(&str)) -> (Config, Vec<String>) {
        let prefix = format!("config {}: ", path.display());
        let mut problems = Vec::new();
        let cfg = Config::load_from(path, |problem| {
            print(&problem);
            problems.push(problem.strip_prefix(&prefix).unwrap_or(&problem).to_owned());
        });
        (cfg, problems)
    }
```

- [x] Implement `src/app/config_notice.rs`:

```rust
//! The box that lists the config lines Litty skipped: someone who starts it
//! from the Dock never sees stderr.

use crate::input::KeyInput;
use crate::platform::gui::Ime;

/// Problems listed before the rest is only counted.
const MAX_LISTED: usize = 5;

/// The box of one window. Its lines are built when it opens, so drawing it
/// allocates nothing.
#[derive(Default)]
pub(super) struct ConfigNotice {
    lines: Vec<String>,
    /// A frame showed the box. Until then no key closes it.
    drawn: bool,
}

impl ConfigNotice {
    /// Open the box with `problems`; none leave it closed.
    pub(super) fn show(&mut self, problems: &[String]) {
        self.lines = lines_for(problems);
        self.drawn = false;
    }

    /// Title, problems and closing hint; empty when the box is closed.
    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }

    pub(super) fn mark_drawn(&mut self) {
        self.drawn = !self.lines.is_empty();
    }

    /// The user typed. True when that closed the box, so the window must be
    /// redrawn.
    pub(super) fn close_on_typing(&mut self) -> bool {
        self.drawn && self.clear()
    }

    /// Close the box. True when it was open.
    pub(super) fn clear(&mut self) -> bool {
        self.drawn = false;
        let open = !self.lines.is_empty();
        self.lines = Vec::new();
        open
    }
}

fn lines_for(problems: &[String]) -> Vec<String> {
    if problems.is_empty() {
        return Vec::new();
    }
    let plural = if problems.len() == 1 { "" } else { "s" };
    let mut lines = vec![format!("{} config problem{plural}", problems.len())];
    // A problem quotes the config line, which may hold anything.
    lines.extend(problems.iter().take(MAX_LISTED).map(|p| p.replace(char::is_control, "\u{fffd}")));
    if problems.len() > MAX_LISTED {
        lines.push(format!("… and {} more", problems.len() - MAX_LISTED));
    }
    lines.push("Press any key to close".into());
    lines
}

/// The problems shown last in any window, so that a new window or a reload
/// does not show the same ones again.
#[derive(Default)]
pub(super) struct ShownProblems(Vec<String>);

impl ShownProblems {
    /// Whether `problems` differ from the last ones, which they replace.
    pub(super) fn changed(&mut self, problems: &[String]) -> bool {
        if self.0 == problems {
            return false;
        }
        self.0 = problems.to_vec();
        true
    }
}

/// Whether a key event is typing: not a release, a modifier on its own, or
/// the repeat of a key held since before the box opened.
pub(super) fn is_typing(event: &KeyInput) -> bool {
    event.pressed && !event.repeat && !crate::keymap::is_modifier_key(&event.logical)
}

/// Whether an input method event is typing, as opposed to a state change.
pub(super) fn types_text(ime: &Ime) -> bool {
    match ime {
        Ime::Preedit(text) => !text.is_empty(),
        Ime::Commit(_) | Ime::Accept => true,
        Ime::Enabled | Ime::Disabled => false,
    }
}
```

- [x] Run both test commands: expect PASS. The items are unused until Task 5, so `clippy -D warnings` runs there; do not commit with an `allow`: commit Tasks 3 to 5 together at Task 5's checkpoint.

### Task 4: Draw the box (RV-51)

Type: feature · Test level: unit for the geometry, GPU test for the cells · Branch: `feat/config-problems-box`
Files: create `src/render/renderer/ui/config_notice.rs`; `src/render/renderer/ui/mod.rs` (`mod` list and one GPU test); `.github/workflows/ci.yml` (test list)
Interfaces: Consumes `Cells`, `DirtyRows`, `Instance`. Produces `config_notice::geometry(lines: &[String], cols, top_rows, total_rows) -> Option<(usize, usize, usize, usize)>` as `(x0, y0, w, h)` and `config_notice::build(&mut Cells, top_rows, total_rows, lines: &[String], &mut DirtyRows)`.

- [x] Failing tests in the new file:

```rust
#[cfg(test)]
mod tests {
    use super::{fit, geometry};

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| t.to_string()).collect()
    }

    #[test]
    fn the_box_is_centred_below_the_bars() {
        // 22 cells of text, a border and a space on each side; 3 lines and a border.
        let lines = lines(&["1 config problem", "line 2: x: bad", "Press any key to close"]);
        assert_eq!(geometry(&lines, 80, 0, 24), Some((27, 9, 26, 5)));
        assert_eq!(geometry(&lines, 80, 2, 24), Some((27, 10, 26, 5)), "two rows of bars");
    }

    #[test]
    fn a_long_line_is_cut_to_the_window() {
        let lines = lines(&["t", &"x".repeat(300)]);
        assert_eq!(geometry(&lines, 80, 0, 24), Some((0, 10, 80, 4)));
        assert_eq!(fit("abcdef", 6), ("abcdef", false));
        assert_eq!(fit("abcdefg", 6), ("abcde", true), "the ellipsis takes a cell");
        assert_eq!(fit("日本語", 5), ("日本", true));
        assert_eq!(fit("日本語", 4), ("日", true), "a wide character is not split");
    }

    #[test]
    fn a_window_too_small_for_the_whole_box_shows_none() {
        let lines = lines(&["title", "problem", "hint"]);
        assert!(geometry(&lines, 20, 0, 5).is_some(), "exact fit");
        assert_eq!(geometry(&lines, 19, 0, 5), None, "too narrow to read");
        assert_eq!(geometry(&lines, 20, 0, 4), None, "a row short");
        assert_eq!(geometry(&lines, 20, 1, 5), None, "the bar takes a row");
        assert_eq!(geometry(&[], 80, 0, 24), None, "closed");
    }
}
```

- [x] Failing GPU test in `ui/mod.rs`, next to `resize_label_draws_the_size_centred_in_its_pane`, with the same setup (`TEST_GPU` lock, atlas, 160x40 `SENTINEL` instances):

```rust
#[cfg(test)]
#[test]
#[ignore = "requires a GPU adapter; run explicitly on macOS and Linux"]
fn config_notice_draws_its_lines_in_a_frame() {
    use crate::render::atlas::{load_font, Atlas, GlyphStyle};
    let _gpu = crate::render::backend::TEST_GPU.lock();
    let (device, queue) = crate::render::backend::shared_device_and_queue();
    let mut atlas = Atlas::new(&device, &queue, load_font(&[]), 16.0);
    const SENTINEL: Instance = Instance { glyph: 7, fg: 0x1111_1180, bg: 0x2222_2280 };
    let mut instances = vec![SENTINEL; 160 * 40];
    let mut dirty = DirtyRows::NONE;
    let mut cells = Cells { atlas: &mut atlas, queue: &queue, instances: &mut instances, cols: 160 };
    let lines: Vec<String> = ["1 config problem", &"é日".repeat(100), "Press any key to close"].map(String::from).into();
    let (x0, y0, w, h) = config_notice::geometry(&lines, 160, 1, 40).expect("the box fits");
    for _ in 0..3 {
        config_notice::build(&mut cells, 1, 40, &lines, &mut dirty);
    }
    assert_eq!(crate::test_alloc::allocations(|| config_notice::build(&mut cells, 1, 40, &lines, &mut dirty)), 0);
    let glyph = |cells: &mut Cells, ch: char| u32::from(cells.atlas.glyph_slots(cells.queue, ch as u32, 1, GlyphStyle::default()).0);
    // 156 cells of room: 51 pairs of `é日` take 153, `é` one more, and `日`
    // would need the cell kept for the ellipsis.
    let expected = [(0, 0, '╭'), (0, w - 1, '╮'), (h - 1, 0, '╰'), (h - 1, w - 1, '╯'), (1, 2, '1'), (2, w - 4, '…'), (3, 2, 'P')];
    for (row, col, ch) in expected {
        let want = glyph(&mut cells, ch);
        assert_eq!(cells.instances[(y0 + row) * 160 + x0 + col].glyph, want, "{ch} at {row},{col}");
    }
    for (i, cell) in cells.instances.iter().enumerate() {
        let (row, col) = (i / 160, i % 160);
        let inside = (y0..y0 + h).contains(&row) && (x0..x0 + w).contains(&col);
        assert_eq!(cell.bg != SENTINEL.bg, inside, "cell {row},{col}");
    }
    assert_eq!(dirty, DirtyRows { lo: y0, hi: y0 + h - 1 });
}
```

- [x] Run `cargo test --bin litty ui::config_notice`: expect a compile error.
- [x] Implement:

```rust
//! Box listing the config lines Litty skipped, centred in the window until a
//! key closes it.

use super::super::Instance;
use super::{Cells, DirtyRows};
use crate::render::atlas::GlyphStyle;
use crate::terminal::grid::char_width;

const BOX_BG: u32 = 0x1819_2490;
const BORDER_FG: u32 = 0x585B_7080;
const TITLE_FG: u32 = 0xFAB3_8780;
const TEXT_FG: u32 = 0xF2F2_F780;
const HINT_FG: u32 = 0xA6AD_C880;
/// Border and one space on both sides.
const FRAME_COLS: usize = 4;
/// A narrower box cuts every problem before its reason.
const MIN_COLS: usize = 20;

fn cells_of(text: &str) -> usize {
    text.chars().map(|c| char_width(c).max(1)).sum()
}

/// Top-left cell and size `(x0, y0, w, h)` of the box for `lines` (title
/// first), or `None` when it is closed or the window cannot hold it.
pub(in crate::render::renderer) fn geometry(lines: &[String], cols: usize, top_rows: usize, total_rows: usize) -> Option<(usize, usize, usize, usize)> {
    let widest = lines.iter().map(|l| cells_of(l)).max()?;
    let w = (widest + FRAME_COLS).max(MIN_COLS).min(cols);
    let h = lines.len() + 2;
    if w < MIN_COLS || top_rows + h > total_rows {
        return None;
    }
    Some(((cols - w) / 2, top_rows + (total_rows - top_rows - h) / 2, w, h))
}

/// The start of `text` that fits `room` cells, and whether an ellipsis (whose
/// cell is reserved) must follow it.
fn fit(text: &str, room: usize) -> (&str, bool) {
    if cells_of(text) <= room {
        return (text, false);
    }
    let mut used = 1;
    let end = text.char_indices().find(|&(_, c)| {
        used += char_width(c).max(1);
        used > room
    });
    (&text[..end.map_or(text.len(), |(i, _)| i)], true)
}

/// Draw the box; nothing when it is closed or does not fit.
pub(in crate::render::renderer) fn build(cells: &mut Cells, top_rows: usize, total_rows: usize, lines: &[String], dirty: &mut DirtyRows) {
    let cols = cells.cols;
    let Some((x0, y0, w, h)) = geometry(lines, cols, top_rows, total_rows) else { return };
    let queue = cells.queue;
    let atlas = &mut *cells.atlas;
    let instances = &mut *cells.instances;
    let mut put = |row: usize, col: usize, ch: char, fg: u32| {
        let width = char_width(ch).max(1);
        let (left, right) = atlas.glyph_slots(queue, ch as u32, width, GlyphStyle::default());
        let i = (y0 + row) * cols + x0 + col;
        instances[i] = Instance { glyph: left as u32, fg, bg: BOX_BG };
        if width == 2 {
            instances[i + 1] = Instance { glyph: right as u32, fg, bg: BOX_BG };
        }
    };
    for row in 0..h {
        let (left, fill, right) = match row {
            0 => ('╭', '─', '╮'),
            _ if row == h - 1 => ('╰', '─', '╯'),
            _ => ('│', ' ', '│'),
        };
        put(row, 0, left, BORDER_FG);
        for col in 1..w - 1 {
            put(row, col, fill, BORDER_FG);
        }
        put(row, w - 1, right, BORDER_FG);
    }
    for (i, line) in lines.iter().enumerate() {
        let fg = match i {
            0 => TITLE_FG,
            _ if i == lines.len() - 1 => HINT_FG,
            _ => TEXT_FG,
        };
        let (shown, cut) = fit(line, w - FRAME_COLS);
        let mut col = FRAME_COLS / 2;
        for ch in shown.chars() {
            put(i + 1, col, ch, fg);
            col += char_width(ch).max(1);
        }
        if cut {
            put(i + 1, col, '…', fg);
        }
    }
    dirty.mark(y0, y0 + h - 1);
}
```

- [x] Run `cargo test --bin litty ui::config_notice` and `cargo test --bin litty -- --ignored config_notice_draws_its_lines_in_a_frame`: expect PASS. Add the GPU test's path to the `X11 swapchain tests` list in `.github/workflows/ci.yml`.

### Task 5: Show the box at start and at a reload (RV-51)

Type: feature · Test level: unit for each decision, end to end for the event loop (a window and real keys; QA) · Branch: `feat/config-problems-box`
Files: `src/app/state.rs:38,64`, `src/app/window.rs:61,105,207,511,623-640`, `src/app/mod.rs:55-77` (struct `App`, built at `:656` and `:720`), `src/app/native_activation_test.rs:291`, `src/app/mod.rs:540-550`, `src/app/window_event.rs:97-117`, `src/render/renderer/frame.rs:104-113,125-150,201,470-480`, `src/render/renderer/mod.rs:616`, `docs/guide/configuration.md:8-11`
Interfaces: Consumes Tasks 3 and 4. Produces `Renderer::config_notice_fits(&self, lines: &[String], bands: usize) -> bool`.

- [x] Failing test in `src/app/config_notice.rs` for the window choice, extracted so that it can be tested without windows:

```rust
    #[test]
    fn the_last_focused_window_shows_the_box() {
        assert_eq!(window_to_show(&[false, true, false]), Some(1));
        assert_eq!(window_to_show(&[true, true]), Some(1), "a new window opens focused, at the end");
        assert_eq!(window_to_show(&[false, false]), Some(1), "Litty is in the background");
        assert_eq!(window_to_show(&[]), None);
    }
```

- [x] Run it: expect a compile error. Implement:

```rust
/// Which window shows the box, given which ones have the focus: the last
/// focused one, else the newest.
pub(super) fn window_to_show(focused: &[bool]) -> Option<usize> {
    focused.iter().rposition(|&f| f).or(focused.len().checked_sub(1))
}
```

- [x] Wire the state: `State` gets `config_problems: Option<Vec<String>>` ("What the last config load found wrong, until the event loop took it") and `config_notice: super::config_notice::ConfigNotice`; `App` gets `shown_config_problems: config_notice::ShownProblems`.
- [x] `build_window`: `let (cfg, mut problems) = config::Config::load_with_problems();`; in the light-mode branch use the second load's problems (`problems = second.1`); `config_problems: Some(problems)`, `config_notice: Default::default()`. `reload_config`: `let (new, problems) = config::Config::load_with_problems(); s.config_problems = Some(problems);` before the `new == old` return.
- [x] `App::show_config_problems`, called in `about_to_wait` next to the resize overlay loop, before the `is_queued` return, so every way a window opens or reloads is covered:

```rust
    /// Show what the last config loads found wrong, once per set of problems.
    fn show_config_problems(&mut self) {
        // Every window loads the same file, so the last answer is the current one.
        let loaded = self.windows.iter_mut().filter_map(|s| s.config_problems.take()).last();
        let Some(problems) = loaded.filter(|p| self.shown_config_problems.changed(p)) else { return };
        let focused: Vec<bool> = self.windows.iter().map(|s| s.focused).collect();
        let target = config_notice::window_to_show(&focused);
        for (i, s) in self.windows.iter_mut().enumerate() {
            let closed = s.config_notice.clear();
            if Some(i) == target {
                s.config_notice.show(&problems);
            } else if !closed {
                continue;
            }
            s.renderer.invalidate();
            s.window.request_redraw();
        }
    }
```

- [x] `render_panes` takes `config_notice: &[String]` after `resize_labels`; `OverlayInputs` carries it; the fractional-scroll snap also applies while the box is really drawn, that is `self.config_notice_fits(config_notice, bands)` (in a window too small for it, snapping every frame would block slow trackpad scrolling); `collect_overlays` draws it right after the resize labels, so the find box, the history popup and the inspector cover it. `render_active` passes `s.config_notice.lines()` and, when `frame_drawn && s.renderer.config_notice_fits(s.config_notice.lines(), bands)`, calls `s.config_notice.mark_drawn()`.

```rust
    /// Whether the box of config problems is open and fits the window.
    pub fn config_notice_fits(&self, lines: &[String], bands: usize) -> bool {
        let (cols, rows) = self.grid_size_for_tabs(bands);
        ui::config_notice::geometry(lines, cols, bands, rows + bands).is_some()
    }
```

- [x] Test the snap: extract `fn overlays_pin_scroll(search_open: bool, inspector: bool, notice_fits: bool) -> bool` in `frame.rs` and assert that each input alone pins and none does not; in Task 4 the geometry test already pins `None` for a small window.
- [x] `window_event.rs`: in `WindowEvent::Key`, next to the bell border: `if config_notice::is_typing(&event) && s.config_notice.close_on_typing() { s.renderer.invalidate(); s.window.request_redraw(); }`; in `WindowEvent::Ime(ime)`, before `handle_ime`: the same with `types_text(&ime) && s.config_notice.close_on_typing()`. The event goes on to the program in both cases.
- [x] Docs: in `docs/guide/configuration.md` after the reload bullets: "A line Litty cannot use is skipped, and the rest of the file still applies. The skipped lines are listed in a box in the window (closed by any key) and on stderr."
- [x] End-to-end check on macOS with a throwaway `HOME` (never the user's own config): `mkdir -p "$T/.litty"; printf 'bogus = 1\nfont-size = 15\n' > "$T/.litty/config"; cargo build && HOME="$T" target/debug/litty` (not `cargo run`: cargo would use that `HOME` too). Expected: the box says "1 config problem / line 1: bogus: unknown option / Press any key to close"; typing `a` closes it and `a` is at the prompt; adding `nope = 2` and reloading shows two problems; reloading again shows nothing; holding the reload shortcut for two seconds after adding a third bad line leaves the box open; removing all three and reloading shows nothing.
- [x] Full verification list. Run `cargo run --release -- +bench-perf` before and after; it stays within its limits.
- [x] `git add` the files of Tasks 3 to 5; `git commit -m "feat(app): show config problems in the window"`; body: why, once per set, drawn without allocating.

### Task 6: Update progress window on Linux (RV-53)

Type: feature · Test level: integration with a real child process (script fixtures), end to end with zenity in a container (QA) · Branch: `feat/linux-update-progress`
Files: `src/platform/linux/dialog.rs:1-5` and its tests; `docs/guide/updates-and-cli.md` (one bullet); `docs/development/building.md:8`
Interfaces: Consumes `dialog_command`, `zenity_bin`, `crate::platform::process::show_notification`. The two `pub fn` keep their signatures.

- [x] Failing tests (they compile and run on Linux only: this file is not built on macOS):

```rust
    #[test]
    fn progress_text_is_escaped_for_zenitys_markup() {
        let args = progress_args("Updating…", r"a < b & c > d \n…");
        assert_eq!(
            args,
            ["--progress", "--pulsate", "--auto-close", "--no-cancel", "--title", "Updating...", "--text", r"a &lt; b &amp; c &gt; d \\n..."]
        );
    }

    #[test]
    fn closing_the_progress_window_ends_and_reaps_its_process() {
        let (path, _marker, _guards) = script_fixture("progress", "exec sleep 1000\n");
        let slot = std::sync::Mutex::new(None);
        show_progress_with(&slot, path.to_str().unwrap(), "T", "x", |_, _| panic!("zenity was there"));
        let pid = slot.lock().unwrap().as_ref().expect("a running window").id() as libc::pid_t;
        close_progress_in(&slot);
        assert!(slot.lock().unwrap().is_none());
        // SAFETY: signal 0 only asks whether the process, zombie or not, exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "process {pid} is gone and reaped");
        close_progress_in(&slot);
    }

    #[test]
    fn a_second_progress_window_replaces_the_first() {
        let (path, _marker, _guards) = script_fixture("progress-twice", "exec sleep 1000\n");
        let slot = std::sync::Mutex::new(None);
        let show = || show_progress_with(&slot, path.to_str().unwrap(), "T", "x", |_, _| panic!("zenity was there"));
        show();
        let first = slot.lock().unwrap().as_ref().unwrap().id();
        show();
        let second = slot.lock().unwrap().as_ref().unwrap().id();
        assert_ne!(first, second);
        // SAFETY: as above.
        assert_eq!(unsafe { libc::kill(first as libc::pid_t, 0) }, -1, "the first window is gone");
        close_progress_in(&slot);
    }

    #[test]
    fn progress_without_zenity_is_a_notification() {
        let slot = std::sync::Mutex::new(None);
        let shown = std::cell::RefCell::new(Vec::new());
        show_progress_with(&slot, "/nonexistent/zenity", "Updating Litty…", "Downloading", |t, x| {
            shown.borrow_mut().push((t.to_string(), x.to_string()));
        });
        assert_eq!(*shown.borrow(), [("Updating Litty…".to_string(), "Downloading".to_string())]);
        assert!(slot.lock().unwrap().is_none());
    }
```

- [x] Run in the Linux container (Podman machine `litty-ci`, image `localhost/litty-linux:latest`; see Global Constraints): expect a compile error.
- [x] Implement, replacing the two empty functions and the file's first line (`//! Modal alerts and the update progress window through zenity.`):

```rust
/// The `zenity` process of the progress window, while one is open.
static PROGRESS: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

/// Show a window with a moving bar that stays until `close_progress_dialog`.
/// Closing it by hand does not stop the work, as on macOS. Without `zenity`
/// the text is shown once as a desktop notification.
pub fn show_progress_dialog(title: &str, text: &str) {
    show_progress_with(&PROGRESS, zenity_bin(), title, text, crate::platform::process::show_notification);
}

pub fn close_progress_dialog() {
    close_progress_in(&PROGRESS);
}

fn show_progress_with(
    slot: &std::sync::Mutex<Option<std::process::Child>>, bin: &str, title: &str, text: &str, notify: impl FnOnce(&str, &str),
) {
    close_progress_in(slot);
    let mut cmd = dialog_command(bin, progress_args(title, text));
    // The open pipe keeps the bar moving; when Litty exits it closes, and with
    // it the window (`--auto-close`).
    cmd.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => *slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child),
        Err(e) => {
            eprintln!("litty: cannot start zenity: {e}");
            notify(title, text);
        }
    }
}

fn close_progress_in(slot: &std::sync::Mutex<Option<std::process::Child>>) {
    let child = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    let Some(mut child) = child else { return };
    // It may have exited already, when the user closed the window; `wait` reaps it either way.
    if let Err(e) = child.kill().and_then(|()| child.wait()) {
        eprintln!("litty: cannot close the progress window: {e}");
    }
}

/// `--progress` has no `--no-markup`: its text is always read as Pango
/// markup, after C-style escapes. Without a UTF-8 locale zenity refuses to
/// start when an argument is not ASCII, so the ellipsis is spelled out.
fn progress_args(title: &str, text: &str) -> Vec<String> {
    let title = &title.replace('…', "...");
    let text = text.replace('…', "...").replace('\\', r"\\").replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    ["--progress", "--pulsate", "--auto-close", "--no-cancel", "--title", title, "--text", &text].into_iter().map(String::from).collect()
}
```

- [x] Run the tests again (container or CI): expect PASS.
- [x] Docs: `updates-and-cli.md`, after the "Update dialog" bullet: "**Progress window**: while Litty checks for or installs an update from the app, a small window says so (on Linux through `zenity`; without it, a desktop notification). Closing it does not stop the update."; `building.md:8`: add the progress window to what zenity is used for.
- [x] Full verification list; `git add src/platform/linux/dialog.rs docs/guide/updates-and-cli.md docs/development/building.md`; `git commit -m "feat(linux): show a progress window during updates"`.

### Task 7: Random and cost tests for images (RV-52)

Type: feature (tests) · Test level: unit · Branch: `test/parser-fuzz`
Files: create `src/test_rng.rs`, `src/test_cost.rs`, `src/terminal/graphics/fuzz_tests.rs`; `src/main.rs:39`, `tests/native_activation.rs`, `src/layering_tests.rs:14` (`TEST_INFRA`); `src/terminal/graphics/mod.rs:13`; `src/terminal/grid/ascii_run_tests.rs:318-330,384`; charges in `src/terminal/graphics/{sixel,animation,png}.rs`
Interfaces: Produces `test_rng::{Rng::new(u64), Rng::next, Rng::below(usize) -> usize, Rng::pick(&[T]) -> &T, rounds(u64) -> u64}`, `test_cost::{charge(usize), measure(f) -> (R, u64)}`.

- [x] Create the helpers; list both in `main.rs` (`#[cfg(test)]`), `native_activation.rs` and `TEST_INFRA`; make `ascii_run_tests.rs` use `Rng` and `rounds(4000)` from there with its current seeds:

```rust
//! Small deterministic random numbers (xorshift), so a failing test repeats.

pub struct Rng(u64);

impl Rng {
    /// `seed` must not be 0: xorshift would stay there.
    pub fn new(seed: u64) -> Self {
        assert_ne!(seed, 0);
        Self(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Rounds of a random test: `default`, or `LITTY_FUZZ_ITERS` for a longer run.
pub fn rounds(default: u64) -> u64 {
    std::env::var("LITTY_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
```

```rust
//! Units of work (pixels, instructions) done on the calling test thread, so a
//! test can bound a parser's cost without a clock.
use std::cell::Cell;

thread_local! {
    static COST: Cell<u64> = const { Cell::new(0) };
}

/// Called by the inner loops of the parsers in test builds only.
pub fn charge(units: usize) {
    COST.set(COST.get().saturating_add(units as u64));
}

pub fn measure<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let before = COST.get();
    let result = f();
    (result, COST.get() - before)
}
```

- [x] Write `src/terminal/graphics/fuzz_tests.rs` (it may use the helpers of `graphics/tests.rs`, made `pub(super)` where needed):

```rust
//! Random input for the image decoders and the image store: no panic, limits
//! kept, books balanced, and work in proportion to the input.

use super::animation::{Image, COMPOSES};
use super::*;
use crate::terminal::grid::Grid;
use crate::test_cost::measure;
use crate::test_rng::{rounds, Rng};
use std::fmt::Write;

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// One kitty graphics command. It never names a medium (`t=`): those are
/// refused today, and a random test must not be what finds that they opened a file.
fn kitty_command(r: &mut Rng) -> String {
    if r.below(5) == 0 {
        // A compose needs an image with two frames, which random numbers hardly ever name.
        let i = 1 + r.below(3);
        let offsets = if r.below(4) == 0 { format!(",x={},y={},w={},h={}", r.below(3), r.below(3), r.below(4), r.below(4)) } else { String::new() };
        let (from, to) = (1 + r.below(3), 1 + r.below(3));
        return format!("\x1b_Ga=t,i={i},f=24,s=1,v=1;/wAA\x1b\\\x1b_Ga=f,i={i},f=24,s=1,v=1;AP8A\x1b\\\x1b_Ga=c,i={i},r={from},c={to}{offsets}\x1b\\");
    }
    const NUMBERS: [u32; 9] = [0, 1, 2, 3, 4, 7, 300, 9000, u32::MAX];
    let (w, h) = (1 + r.below(4), 1 + r.below(4));
    let format = *r.pick(&[24usize, 32, 100]);
    let mut out = format!("\x1b_Ga={},i={},f={format},s={w},v={h}", r.pick(&['t', 'T', 'T', 'f', 'f', 'c', 'c', 'a', 'p', 'd', 'q']), r.below(4));
    for key in ["x", "y", "w", "h", "X", "Y", "c", "r", "z", "p", "C", "U", "m", "I", "q", "s", "v", "P", "Q", "H", "V"] {
        if r.below(5) == 0 {
            let n = if r.below(3) == 0 { *r.pick(&NUMBERS) } else { r.below(4) as u32 };
            write!(out, ",{key}={n}").unwrap();
        }
    }
    if r.below(6) == 0 {
        write!(out, ",d={}", r.pick(&['a', 'A', 'i', 'I', 'c', 'C', 'p', 'P', 'z', 'Z', 'x', 'y', 'f', '?'])).unwrap();
    }
    let mut len = w * h * if format == 24 { 3 } else { 4 };
    if r.below(8) == 0 {
        len = r.below(70);
    }
    let pixels: Vec<u8> = (0..len).map(|_| r.next() as u8).collect();
    write!(out, ";{}\x1b\\", base64(&pixels)).unwrap();
    out
}

fn sixel_body(r: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..r.below(40) {
        match r.below(12) {
            0 => write!(out, "\"1;1;{};{}", r.pick(&[0, 1, 40, 8192, 99999]), r.pick(&[0, 1, 40, 8192])).unwrap(),
            1 => write!(out, "#{};2;{};{};{}", r.below(300), r.below(120), r.below(120), r.below(120)).unwrap(),
            2 => write!(out, "#{};1;{};{};{}", r.below(300), r.below(400), r.below(120), r.below(120)).unwrap(),
            3 => write!(out, "!{}", r.pick(&[0u64, 1, 200, 8192, 99999999999])).unwrap(),
            4 => out.push('$'),
            5 => out.push('-'),
            6 => out.push(*r.pick(&['"', '#', '!', ';', '\n', '\u{7f}'])),
            _ => out.push((0x3F + r.below(64) as u8) as char),
        }
    }
    out
}

/// The store's byte count and eviction order match its images, within limits.
fn check_store(store: &Store, input: &str) {
    assert_eq!(store.bytes, store.images.values().map(Image::bytes).sum::<usize>(), "byte count after {input:?}");
    let mut order = store.order.clone();
    order.sort_unstable();
    let mut ids: Vec<u32> = store.images.keys().copied().collect();
    ids.sort_unstable();
    assert_eq!(order, ids, "eviction order after {input:?}");
    assert!(store.bytes <= STORE_LIMIT && ids.len() <= MAX_IMAGES, "{input:?}");
    assert!(store.placements.len() <= MAX_PLACEMENTS && store.virtuals.len() <= MAX_VIRTUALS, "{input:?}");
}

#[test]
fn random_image_commands_keep_the_store_consistent() {
    let mut r = Rng::new(0x5EED_1A6E);
    let mut stored = 0;
    COMPOSES.set(0);
    for _ in 0..rounds(300) {
        let mut grid = Grid::new(20, 6);
        let mut parser = vte::Parser::new();
        let mut input = String::new();
        for _ in 0..30 {
            input.push_str(&match r.below(10) {
                0 => format!("\x1bP0;1q{}\x1b\\", sixel_body(&mut r)),
                1 => "\r\n\n\n".into(),
                2 => (*r.pick(&["\x1b[2J", "\x1b[3J", "\x1b[?1049h", "\x1b[?1049l", "\x1bc", "\x1b[H"])).into(),
                _ => kitty_command(&mut r),
            });
        }
        let mut fed = 0;
        while fed < input.len() {
            fed += grid.feed_bytes(&mut parser, &input.as_bytes()[fed..]);
            grid.response.clear();
            check_store(&grid.graphics, &input);
        }
        stored += grid.graphics.images.len();
    }
    let composed = COMPOSES.get();
    assert!(stored > 0 && composed >= 100, "stored {stored}, composed {composed}: the generator is wrong");
}

#[test]
fn random_sixels_decode_to_whole_images() {
    let mut r = Rng::new(0x51CE1);
    let mut decoded = 0;
    for _ in 0..rounds(2000) {
        let body = sixel_body(&mut r);
        if let Some((w, h, rgba)) = decode_sixel(body.as_bytes(), r.below(2) == 0) {
            assert_eq!(rgba.len(), w as usize * h as usize * 4, "{body:?}");
            assert!(w <= MAX_SIDE && h <= MAX_SIDE && rgba.len() <= MAX_PIXELS * 4, "{body:?}");
            decoded += 1;
        }
    }
    assert!(decoded > 0, "no body decoded: the generator is wrong");
}

#[test]
fn damaged_pngs_are_refused_or_decode_to_whole_images() {
    let mut r = Rng::new(0x9_4E47);
    let pixels: Vec<u8> = (0..16 * 16 * 3).map(|i| (i * 7) as u8).collect();
    let valid = png::encode_test_png(16, 16, 2, &pixels);
    let mut refused = 0;
    for _ in 0..rounds(2000) {
        let mut data = valid.clone();
        for _ in 0..1 + r.below(3) {
            let at = r.below(data.len());
            data[at] = r.next() as u8;
        }
        if r.below(4) == 0 {
            data.truncate(r.below(data.len()));
        }
        match png::decode_png(&data) {
            Ok((w, h, rgba)) => assert_eq!(rgba.len(), w as usize * h as usize * 4, "{data:?}"),
            Err(_) => refused += 1,
        }
    }
    assert!(refused > 0, "no damage was noticed");
}

/// The zlib reader on its own: no chunk checksum stops the damage early.
#[test]
fn random_deflate_streams_stay_within_the_output_limit() {
    const LIMIT: usize = 4096;
    let mut r = Rng::new(0xDEF1A7E);
    let compressed = png::zlib_compress_zeros(2000);
    let (mut decoded, mut refused) = (0, 0);
    for _ in 0..rounds(4000) {
        let data = if r.below(2) == 0 {
            let mut data = compressed.clone();
            let at = 2 + r.below(data.len() - 2);
            data[at] ^= 1 << r.below(8);
            data
        } else {
            // A final block with fixed (1) or dynamic (2) Huffman codes, then noise.
            let mut data = vec![0x78, 0x01];
            data.extend((0..8 + r.below(120)).map(|_| r.next() as u8));
            data[2] = data[2] & !7 | 1 | (1 + r.below(2) as u8) << 1;
            data
        };
        let (result, cost) = measure(|| png::zlib_decompress_with_limit(&data, LIMIT));
        assert!(cost <= LIMIT as u64, "{cost} bytes written for {data:?}");
        match result {
            Ok(out) => {
                assert!(out.len() <= LIMIT);
                decoded += 1;
            }
            Err(_) => refused += 1,
        }
    }
    assert!(png::zlib_decompress_with_limit(&compressed, LIMIT).is_ok_and(|out| out == [0; 2000]));
    assert!(refused > 0, "decoded {decoded}: no damage was noticed");
}

#[test]
fn png_work_is_bounded_by_its_pixels() {
    for side in [16u32, 64] {
        let pixels = vec![9; (side * side * 3) as usize];
        let data = png::encode_test_png(side, side, 2, &pixels);
        let (image, cost) = measure(|| png::decode_png(&data));
        assert!(image.is_ok());
        // Inflated once and unfiltered once: each row has one filter byte.
        let raw = u64::from(side * (side * 3 + 1));
        assert!((raw..=2 * raw).contains(&cost), "{side}: {cost} for {raw} bytes");
    }
}

#[test]
fn a_kitty_frame_command_touches_each_pixel_a_bounded_number_of_times() {
    let side = 256;
    let mut store = Store::default();
    store.insert(1, side, side, vec![255; (side * side * 4) as usize]);
    for command in ["Ga=f,i=1,s=1,v=1,f=32;/////w==", "Ga=c,i=1,r=1,c=2", "Ga=c,i=1,r=1,c=2,C=1"] {
        let (reply, cost) = measure(|| {
            let (cmd, payload) = parse_kitty(command.as_bytes()).unwrap();
            store.kitty(cmd, payload)
        });
        // One copy of the frame and one pass over the rectangle.
        assert!(cost <= 2 * u64::from(side * side), "{command}: {cost} pixels, reply {:?}", reply.1);
        assert!(cost > 0, "{command} was not counted");
    }
}

#[test]
fn sixel_work_grows_with_its_input() {
    let cost = |body: String| {
        let (image, cost) = measure(|| decode_sixel(body.as_bytes(), true));
        assert!(image.is_some());
        cost
    };
    for (name, body) in [
        ("columns", (|n| "~".repeat(n)) as fn(usize) -> String),
        ("bands", |n| "~-".repeat(n)),
        ("colors", |n| "#1~$#2~$".repeat(n)),
    ] {
        let (once, twice) = (cost(body(600)), cost(body(1200)));
        // About 2 when linear, 4 when each column reallocates the canvas.
        assert!(once > 0 && twice <= 3 * once, "{name}: {once} then {twice}");
    }
}
```

  `Image` is `super::animation::Image`; `png` and the constants are visible from `graphics`; adapt a `use` path when it is not, but do not widen a visibility past `pub(super)`. `store.kitty`'s return type: use what `graphics/tests.rs:128` does.
- [x] Run `cargo test --bin litty graphics::fuzz_tests`: expect FAIL in the three tests that need a cost above 0 (kitty frame, sixel growth, PNG work), the rest passes or shows a real defect (see Global Constraints).
- [x] Before the first run, add the counter the store test reads to `animation.rs`, and in `finish_frame`, after the `self.bytes = …` line, `#[cfg(test)] if compose { COMPOSES.set(COMPOSES.get() + 1); }`:

```rust
#[cfg(test)]
thread_local! {
    /// Frames composed by `a=c` on this thread, so a random test can tell that it reaches them.
    pub(super) static COMPOSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
```

- [x] Charge the work, each line `#[cfg(test)] crate::test_cost::charge(…);`: `SixelCanvas::put` (1), `SixelCanvas::reallocate` (`stride * rows`), the RGBA conversion in `decode_sixel` (`max_w * max_h`); `BaseFrame::compose` (`width * height` for the copy, `w * rows` for the pass); in `png.rs` the bytes each block writes to `out`, charged where they are written so that a refused stream counts too, and `line.len()` in `unfilter`.
- [x] Run again: expect PASS. Prove two tests can fail, then restore: make `finish_frame` skip `self.bytes = …` (the store test must fail), and make `reallocate` run on every new column (the sixel cost test must fail). If a measured ratio of correct code is over 3 because a doubling step falls between the two sizes, choose sizes on the same side of the step, not a larger bound.
- [x] Full verification list; `git add` these files; `git commit -m "test(graphics): fuzz the image decoders and bound their work"`.

### Task 8: Random and cost tests for the find patterns (RV-52)

Type: feature (tests) · Test level: unit · Branch: `test/parser-fuzz`
Files: `src/terminal/regex_lite/tests.rs`; charges in `src/terminal/regex_lite/{backtrack,exec}.rs`
Interfaces: Consumes `test_rng`, `test_cost` (Task 7).

- [x] Add to `tests.rs`:

```rust
/// A random pattern of ordinary syntax. Groups nest at most three deep: eight
/// levels of `{256}` overflow the prefilter in debug builds (RV-71).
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
        let mut scratch = super::exec::Scratch::new(prog);
        let slow = prog.find_pike(&text, 0, &mut scratch);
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
```

  Use the accessors `Match` really has (`start`/`end` may be fields).
- [x] Run `cargo test --bin litty regex_lite`: expect FAIL only in the last test ("charged only 0").
- [x] Charge 1 per dispatched instruction in `Backtracker::run` and per character in `run_class_loop`, 1 per instruction in `match_linear`, and 1 per thread stepped and per instruction popped in `find_pike` / `add_thread` (`#[cfg(test)]`).
- [x] Run again: expect PASS. If a pattern without a retry exceeds the bound because many branches share a tail, raise the factor to twice the largest one seen and note the pattern in the comment. Prove the test can fail: make `visit` always return `Ok(true)` for a pattern without a loop on empty input (or drop the shared bitset between starts by calling `reset` before each `run`), see it fail, restore.
- [x] Full verification list; `git commit -m "test(search): fuzz find patterns and bound their work"`.

### Task 9: Random tests for the VT stream (RV-52)

Type: feature (tests) · Test level: unit · Branch: `test/parser-fuzz`
Files: create `src/terminal/grid/fuzz_tests.rs`; `src/terminal/grid/mod.rs:22`
Interfaces: Consumes `test_rng` (Task 7), `Grid::{new, feed_bytes, resize}` and its private `cur`.

- [x] Write the test. `ascii_run_tests.rs` compares two paths on small parameters; this one uses extreme parameters, every final byte, unfinished strings and resizes in between:

```rust
//! Random escape sequences with extreme parameters, and resizes between them:
//! the grid must not panic and its cursor must stay on the screen.

use super::*;
use crate::test_rng::{rounds, Rng};

fn sequence(r: &mut Rng) -> Vec<u8> {
    const NUMBERS: [&str; 10] = ["", "0", "1", "2", "3", "5", "80", "65535", "65536", "99999999999999999999"];
    const STRINGS: [&str; 12] = [
        "0;title", "2;", "4;1;?", "4;1;#ff0000", "7;file:///tmp", "8;;https://a.test", "8;;", "9;4;1;50", "10;?", "52;c;?", "104", "133;A",
    ];
    let mut out = Vec::new();
    match r.below(10) {
        0..=4 => {
            out.extend(b"\x1b[");
            if r.below(3) == 0 {
                out.push(*r.pick(b"?>=<!"));
            }
            for _ in 0..r.below(5) {
                out.extend(r.pick(&NUMBERS).as_bytes());
                out.push(*r.pick(b";;;:"));
            }
            if r.below(6) == 0 {
                out.push(*r.pick(b" $'\"*"));
            }
            out.push(0x40 + r.below(0x3F) as u8);
        }
        5 => out.extend([0x1b, 0x20 + r.below(0x5F) as u8]),
        6 => {
            out.extend(b"\x1b]");
            out.extend(r.pick(&STRINGS).as_bytes());
            // One in four stays open and swallows what follows.
            out.extend(*r.pick(&[&b"\x07"[..], b"\x1b\\", b"\x18", b""]));
        }
        7 => {
            out.extend(b"\x1bP");
            out.extend(r.pick(&["$qm", "+q544e", "1$r0m", "q~", "zz"]).as_bytes());
            out.extend(*r.pick(&[&b"\x1b\\"[..], b"\x9c", b"\x1a", b""]));
        }
        8 => out.extend((0..r.below(12)).map(|_| r.next() as u8)),
        _ => out.extend(r.pick(&["plain text", "日本語", "e\u{301}", "👨\u{200d}👩", "\r\n", "\t", "\u{5d0}\u{5d1}"]).as_bytes()),
    }
    out
}

#[test]
fn random_sequences_with_extreme_parameters_keep_the_cursor_on_screen() {
    let mut r = Rng::new(0x7E57_57E4);
    for round in 0..rounds(1500) {
        let mut grid = Grid::new(1 + r.below(30), 1 + r.below(10));
        let mut parser = vte::Parser::new();
        let mut input: Vec<u8> = Vec::new();
        for _ in 0..40 {
            let bytes = sequence(&mut r);
            input.extend(&bytes);
            let mut fed = 0;
            while fed < bytes.len() {
                fed += grid.feed_bytes(&mut parser, &bytes[fed..]);
            }
            if r.below(12) == 0 {
                grid.resize(1 + r.below(40), 1 + r.below(12));
            }
            // Read directly: the accessors clamp what they return.
            let (col, row) = (grid.cur.col, grid.cur.row);
            assert!(col <= grid.cols && row < grid.rows, "round {round}: cursor {col},{row} after {:?}", String::from_utf8_lossy(&input));
            assert!(grid.response.len() <= 64 * 1024, "round {round}: a reply without a bound");
            grid.response.clear();
        }
    }
}
```

- [x] Run `cargo test --bin litty grid::fuzz_tests`: it passes, or shows a real defect (see Global Constraints). Prove it can fail: remove the row clamp in `goto_row` (`src/terminal/grid/mod.rs:1001`), see it fail, restore.
- [x] Run all fuzz tests once longer: `LITTY_FUZZ_ITERS=100000 cargo test --release --bin litty fuzz` and `… regex_lite::tests::random`, `… garbage`; record rounds and time in the PR. REP with a huge count is slow (RV-72): if the VT run is dominated by it, leave `b` out of the final bytes for this longer run only and say so.
- [x] Check the added time of a debug `cargo test`: under 3 s per test, else lower the default rounds.
- [x] Full verification list; `git commit -m "test(grid): fuzz escape sequences with extreme parameters"`.

### Task 10: Verification & Docs

Type: docs · Branch: `docs/improvements-plan` for this file
Files: this plan; `docs/plans/2026-12-22-project-review-backlog.md` only after the merges
RED: n/a — no executable behavior, checked by the reports below.

- [x] Each branch: up to date with `origin/main`; `cargo check`, Linux check, `cargo test`, `cargo clippy --all-targets -- -D warnings`, `git diff --check` on the final commit, results quoted in the PR.
  The docs-only #231 quotes none.
- [x] Each code branch: one independent review (`code-review-strict`); findings fixed or answered.
- [x] QA (`qa` agent, throwaway `HOME`, never the user's config or history), one verdict with evidence per criterion:
  1. RV-50: a copy of the example block as `config` starts Litty with nothing on stderr; the same block from `origin/main` prints four problems.
  2. RV-51 on macOS: every expectation of Task 5's end-to-end step; also with two windows (one box), with the find box open, after a resize, and with a 30-line config of bad lines ("… and 25 more"); idle CPU 0 % while the box is shown.
  3. RV-52: three `cargo test` runs in a row pass; time added.
  4. RV-53 in the Linux container with zenity and Xvfb: the window appears for a check and disappears with the result; killing Litty closes it; without zenity a notification is sent. Once with `LC_ALL` unset and once with `C.UTF-8`.
  5. RV-54: the README link opens the right bullet.
- [x] Push each branch and open its PR; watch CI; report links, QA verdicts and what was not run.
- [x] After the user merged: tick RV-50 to RV-54 and RV-13 in the backlog with PR numbers, update Progress, Done log and Next up, in the PR of this plan. Not before: an item is ticked when it is merged and verified.
