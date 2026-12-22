# Project review — backlog (2026-12-22)

Tracks what the whole-project review of `c8682ff` (v0.15.2) found: what to do
first, and what is done. Four independent reviewers covered code quality,
architecture, features and performance; a fifth pass challenged their
findings and looked for what they missed.

**Next up:** RV-03.
**State:** fixing is on hold (maintainer, 2026-12-22); the hold was lifted for
RV-01 and RV-02 only, both fixed on `fix/non-us-keyboard`, not merged.
RV-24 is closed: a re-run showed it was machine load.

## How to use

- Work groups top to bottom: they are sorted by user impact against effort.
- Tick `[x]` when the fix is merged **and** verified (CLAUDE.md verification
  steps), add the PR number, then update [Progress](#progress), the
  [Done log](#done-log) and **Next up**.
- Bugs start with a failing regression test. Nothing here was reproduced in
  the running app, so reproduce first; close an item that does not reproduce
  instead of fixing it.
- Items marked **needs decision** wait for [Decisions](#decisions).

Effort: **S** one function or file · **M** several files or a design choice ·
**L** cross-module. Severity: High / Medium / Low.
Evidence: **code** = traced in the source; **run** = that code was compiled
and run on its own, outside the app; **unconfirmed** = one link in the chain
was not checked.

## Progress

| # | Group | Worst | Effort | Items | Done |
| --- | --- | --- | --- | --- | --- |
| 1 | Keyboard on non-US layouts | High | S–M | 2 | 0 |
| 2 | Bounded image and colour work | Medium | M | 4 | 0 |
| 3 | Linux shader drift | Medium | S–M | 2 | 0 |
| 4 | Docs match reality | Medium | S | 6 | 0 |
| 5 | Terminal protocol gaps | Medium | S | 2 | 0 |
| 6 | macOS IME position | Medium | S–M | 1 | 0 |
| 7 | Release gates | Medium | S | 2 | 0 |
| 8 | Privacy: history and AI | Medium | S | 2 | 0 |
| 9 | Performance guards | Medium | S–M | 4 | 1 |
| 10 | Structure and small features | Medium | S–M | 4 | 0 |
| 11 | Low priority | Low | S–M | 19 | 0 |
| 12 | Not reviewed or measured yet | — | — | 6 | 0 |
| 13 | Improvements | — | S–M | 5 | 0 |

## Decisions

- [x] **D1** — RV-02: what does Option do by default on macOS, type the
  layout's character or act as Meta? Proposed: type the character, plus a
  `macos-option-as-alt` key (`true`, `false`, `left`, `right`, as in Ghostty).
  Decided 2026-12-22 (maintainer): as proposed; the default is `false`.
- [ ] **D2** — RV-18: when the Linux binary passes 5,000,000 bytes, shrink or
  drop `naga` (custom shaders, about 1.4 MB), or raise the budget?
- [ ] **D3** — RV-16: answer an OSC 52 read with an empty reply, or stop
  advertising `Ms`? Reading the clipboard stays refused either way.
- [ ] **D4** — RV-20: when a deleted entry belongs to another shell's history
  file, only report it, or delete it there too? Editing only the active
  shell's file was a deliberate choice (`docs/plans/0.5.0.md`).

## 1. Keyboard on non-US layouts

- [ ] **RV-01** (High, S, both platforms, code + run) — Ctrl+letter sends
  nothing on a non-Latin layout (Russian, Greek, Hebrew, Arabic), so Ctrl+C
  cannot interrupt a program. `encode` in `src/keymap.rs:611` accepts only
  ASCII and returns `None` otherwise. The macOS system layouts give U+0441,
  U+03C8, U+05D1 and U+0630 for the C key, so all four are affected.
  Fix: fall back to the key's US position (`us_layout_char`,
  `src/keymap.rs:1016`). Test-plan case C-24 covers this and was never run;
  check there whether Linux Ctrl+Shift shortcuts fail the same way.
  Fixed on `fix/non-us-keyboard`, not merged. Real key presses on a foreign
  layout are still a manual check.
- [ ] **RV-02** (High, M, macOS, code + run) —
  Option+letter works neither as Meta nor as text: `encode` prefixes ESC to
  the composed character (`src/platform/macos/native/events.rs:198`,
  `src/keymap.rs:624`). US Option+B sends `ESC ∫`; German Option+L sends
  `ESC @`, so `@` cannot be typed at a prompt. The system layouts confirm
  those characters. Dead keys are fine.
  Fixed on `fix/non-us-keyboard`, not merged. Real key presses on a foreign
  layout are still a manual check.

## 2. Bounded image and colour work

- [ ] **RV-03** (Medium, M, code + run) — Kitty `a=c` composes a whole image
  under the grid lock with no limit (`src/terminal/graphics/animation.rs:186`;
  lock per 8 KB chunk, `src/terminal/pty.rs:154`). 55 ms per command for a
  4096x4096 image (up to 246 ms on a loaded machine) and hundreds fit in one
  chunk, so hostile output can freeze every window.
  Fix: a pixel budget, or compose off the lock through `ImageJob`.
- [ ] **RV-04** (Medium, S–M, code + run) — every scrolled line rescans all
  images x placements while any image is in scrollback
  (`src/terminal/grid/storage.rs:246`, `src/terminal/graphics/store.rs:248`).
  0.12–0.18 ms per line at 1,024 images; affects normal use with many sixel
  plots.
  Fix: prune only when the first retained line passes a placement's end.
- [ ] **RV-05** (Medium, S, code + run) — a 20-byte sixel costs 14 s of CPU
  (38 s on a loaded machine): near the pixel cap the canvas grows one column
  at a time (`src/terminal/graphics/sixel.rs:156`). Only that pane stalls.
  Fix: grow geometrically up to the cap.
- [ ] **RV-06** (Low, S–M, code) — each OSC 4 that changes a colour scans the
  whole scrollback (`src/terminal/grid/colors.rs:322`).
  Fix: collect the pairs and apply them once per chunk.

## 3. Linux shader drift

- [x] **RV-07** (Medium, S, code) — `shader.spv` is older than `shader.wgsl`,
  so with two or more tabs v0.15.2 draws Linux tab pills up to 3 columns off
  their titles and click targets (recomputed for 60–240 columns). Already in
  `ROADMAP.md` (Verification debt); tick both.
  Rebuilt 2026-12-22; not drawn on Linux yet.
- [ ] **RV-08** (Medium, S–M, code) — nothing ties the two files together:
  no build or CI step parses the WGSL or compares the outputs.
  Fix: `naga` (`wgsl-in`) as a dev-dependency and a test that validates each
  WGSL file and compares it with the checked-in SPIR-V. Do it with RV-07.

## 4. Docs match reality

- [ ] **RV-09** (Medium, S) — `README.md:36` says the features run stably on
  Linux; `ROADMAP.md:61` says Linux is not yet stable.
- [ ] **RV-10** (Medium, S) — `README.md:12` claims about 4 ms latency and
  120 Hz; `performance.md` records 6.6–7.1 ms p50 under load (3.1–3.6 ms
  idle) and ISSUE-003 records 60 fps scrolling. `README.md:20` says 58 / 20 MB;
  the last measurement is 76 / 30 MB.
- [ ] **RV-11** (Low, S) — `docs/development/architecture.md:21`,
  `docs/guide/features.md:3` and `src/main.rs:1` still describe `wgpu` and
  `winit`, both removed. The architecture page also omits the layers.
- [ ] **RV-12** (Medium, S) — `docs/guide/configuration.md:56,121` documents
  `confirm-close-surface = running | never`; the parser rejects both
  (`src/config.rs:542`). Accept them as aliases or fix the page.
- [ ] **RV-13** (Low, S) — `bell-audio-path` is documented as defaulting to
  System Glass but has no default, so `bell-features = audio` alone is silent;
  `bell-features = system` does nothing on Linux and the page does not say so.
- [ ] **RV-14** (Low, S) — undocumented: `+list-themes` and `+bench-*` in the
  CLI guide; four Ghostty keys accepted and ignored (`src/config.rs:638`);
  Ctrl+Cmd+F for macOS full screen; Linux shortcuts that shadow shell keys
  (Ctrl+Shift+-, and Alt+1..9 / Ctrl+6 with two or more tabs).

## 5. Terminal protocol gaps

- [ ] **RV-15** (Medium, S, code) — REP (`CSI Pn b`) is ignored although the
  ncurses 6 entry for `xterm-256color` advertises it, so curses programs in a
  C/POSIX locale draw one character instead of a run. Affects Linux, SSH and
  Homebrew programs; the terminfo macOS ships has no REP.
- [ ] **RV-16** (Low, S, **needs decision D3**, unconfirmed) — an OSC 52 read
  is dropped silently (`src/terminal/grid/perform.rs:419`) while XTGETTCAP
  advertises `Ms`; Neovim over SSH may wait for a timeout. Neovim not run.

## 6. macOS IME position

- [ ] **RV-17** (Medium, S–M, code) — the candidate window does not follow the
  cursor: `set_ime_cursor_area` is a no-op
  (`src/platform/macos/native/window.rs:686`) and `firstRectForCharacterRange`
  returns the window frame (`src/platform/macos/native/view.rs:410`). The
  full-test backlog accepted this for the bars only; it affects the prompt
  too. Matters for Chinese, Japanese and Korean input.

## 7. Release gates

- [ ] **RV-18** (Medium, S, **D2 only if shrinking fails**) — the Linux binary
  has 8,088 bytes left of its 5,000,000-byte budget and `release.yml` never
  checks it. Fail the job above the budget; try `opt-level = "s"` for `naga`.
- [ ] **RV-19** (Low, S) — the Linux release job runs no test on the binary it
  ships. Add at least a `--version` smoke run.

## 8. Privacy: history and AI

- [ ] **RV-20** (Medium, S, **needs decision D4**, code) — deleting a history
  entry reports success when nothing was removed: `src/terminal/history.rs:287`
  discards the `false` result. Happens for an entry from another shell's file,
  and for a command zsh has not written yet. The entry, possibly a password,
  stays on disk and comes back.
- [ ] **RV-21** (Low, S, code) — AI redaction misses JSON such as
  `"api_key": "..."`: the closing quote stops the match
  (`src/ai/redact.rs:285`).

## 9. Performance guards

- [ ] **RV-22** (Medium, S–M, code) — `+bench-perf` and `+bench-stress` call
  `vte::Parser::advance` directly (`src/bench.rs:422,626`) while the app uses
  `Grid::feed_bytes` (`src/terminal/pty.rs:157`), so the release gate and the
  published lines/s do not cover the production path. Re-baseline the limits.
- [x] **RV-23** (Low, S, code) — a window covered while a frame is deferred
  keeps waking about 60 times a second until shown: the `sync_pending` timer
  is armed before the occluded check (`src/app/mod.rs:580`). May be one cause
  of ISSUE-010 (not verified).
  Fixed 2026-12-22 while measuring ISSUE-010.
- [x] **RV-24** (Low, S) — `+bench-perf` failed 2 of 3 runs on 2026-12-22 (PTY
  spawn 6.77 and 6.57 ms, limit 6; DSR in one run) at load 22–33. Closed, not
  a regression: the same binary passed 3 of 3 at load 8 (spawn 3.84–4.42 ms).
- [ ] **RV-25** (Low, M) — idle CPU and closed-window RAM, both core
  invariants, have no automated check in CI or `scripts/pre-release-check.sh`.

## 10. Structure and small features

- [ ] **RV-26** (Low, S, code) — pane removal exists twice with different
  focus rules (`src/app/tabs.rs:298`, `src/app/user_event.rs:36`), so closing
  by shortcut and by `exit` focus different panes. Fix: one `Tab::remove_pane`.
- [ ] **RV-27** (Medium, S) — no bindable `toggle_fullscreen` action, and no
  way to enter full screen from Litty on Linux.
- [ ] **RV-28** (Medium, M, code) — `src/platform/{macos,linux}/activation.rs`
  are near copies of security-sensitive code (1,001 identical lines out of
  1,057 and 1,184); a fix can reach one and miss the other. Move the body into
  the existing `src/platform/activation.rs`, keep the OS primitives.
- [ ] **RV-29** (Low, S, code) — the OSC 7 host is ignored
  (`src/terminal/grid/control.rs:144`): after `cd /etc` over SSH, a new tab
  opens in the local `/etc`. Accept only an empty or local host.

## 11. Low priority

Take these when working nearby.

- [ ] **RV-30** (S, run) — a pasted find regex nested about 20,000 deep
  overflows the stack and aborts the app (`src/terminal/regex_lite/syntax.rs:285`).
- [ ] **RV-31** (S, unconfirmed) — the PTY master is inheritable until exec is
  confirmed (`src/terminal/pty.rs:1052` to `:1218`). Ordinary spawns only;
  the strict path already sets close-on-exec.
- [ ] **RV-32** (M, code) — opening a window after a config edit recolours the
  older windows until they are focused (`src/app/window.rs:60`).
- [ ] **RV-33** (S, code) — a config reload does not clamp `font-size` to 6–72
  as a new window does (`src/app/window.rs:549`).
- [ ] **RV-34** (S, code) — the OSC 7 emitters in `src/shell/` encode spaces
  but not `%`, so a directory named `a%41` is reported as `aA`.
- [ ] **RV-35** (S, unconfirmed) — the fish script may not remove Litty's
  entry from `XDG_DATA_DIRS` (`src/shell/litty-integration.fish:9`).
- [ ] **RV-36** (S, code) — Linux `toggle_secure_input` shows a lock in the
  title although nothing is secured (`src/app/actions.rs:165`). Only if the
  user binds it; the guide calls it a macOS action.
- [ ] **RV-37** (S, code) — small allocations on event paths: redraw list
  (`src/platform/macos/native/app.rs:356`), pane rectangles per mouse event
  (`src/app/pointer.rs:50`). No test counts allocations in `render_panes`.
- [ ] **RV-38** (M, code) — with a full glyph atlas, each new glyph rebuilds
  all rows (`src/render/renderer/frame.rs:172`). Cost not measured.
- [ ] **RV-39** (S, code) — a blocking `is_dir` on the UI thread
  (`src/tab.rs:47`) can freeze the app on a dead network mount.
- [ ] **RV-40** (M, unconfirmed) — rendering waits for vsync on the main
  thread on macOS and X11, up to one refresh. Overlaps ISSUE-003 / D8.
- [ ] **RV-41** (S) — two base64 decoders (`src/terminal/grid/control.rs:165`,
  `src/terminal/graphics/kitty.rs:336`).
- [ ] **RV-42** (M) — benchmark code sits in the production event loop
  (`src/app/mod.rs`), and there is no library target, so
  `tests/native_activation.rs` recompiles every module.
- [ ] **RV-43** (S) — three tests assert wall-clock limits and may flake under
  load: `src/terminal/pty.rs:2111`, `src/platform/clipboard.rs:399`,
  `src/ai/http.rs:242`. None was seen failing.
- [ ] **RV-55** (S, code) — a program with Kitty flag 1 but not 4 gets
  `CSI 1089;5u` for Ctrl+C on a Russian layout and cannot tell which key it
  was.
- [ ] **RV-56** (S, code) — Alt-only chords on a non-Latin layout send `ESC` and
  the layout's letter (`Alt+С`).
- [ ] **RV-57** (M, code) — a key that types ASCII punctuation on a non-Latin
  layout is not mapped to its Latin letter (Greek `Q` types `;`, Hebrew `Q`
  types `/`) in Linux chords, nor in Cmd chords and Shift levels (macOS Arabic
  `Shift+P` types `[`). With Ctrl on macOS it works: the key event carries the
  layout's own control code. The other events carry nothing that tells such a
  key from a real punctuation key.
- [ ] **RV-58** (S, code) — letter keys of rare scripts that type marks from
  U+2C00 up (some of Pahawh Hmong, Osage, Syriac, Wancho) keep the mark.
- [ ] **RV-59** (S, code) — the find box types the letter of an unmapped Alt
  chord (Linux, and macOS with option-as-alt; `src/app/search_ui.rs`).

## 12. Not reviewed or measured yet

- [ ] **RV-44** — review X11, XIM, Wayland, portal and `notify_bus` end to end.
- [ ] **RV-45** — review the Vulkan backend, CoreText and the Linux atlas FFI.
- [ ] **RV-46** — review `search.rs` internals, custom shader loading and the
  shell scripts under fish, elvish and bash 4+.
- [ ] **RV-47** — review the deb/rpm scripts and `bundle_macos.sh`.
- [ ] **RV-48** — measure RAM, input latency, scroll FPS and PTY throughput
  (these benchmarks open windows).
- [ ] **RV-49** — run the test suite on real Linux at this commit.

## 13. Improvements

Not defects: changes that stop the same kinds of problem from coming back, or
that help users notice them. RV-50 and RV-51 first; they fit well next to
group 4.

- [ ] **RV-50** (S) — test the docs against the code: every key, accepted value
  and default in `docs/guide/configuration.md`, and its example file, must
  pass through the config parser. No test reads the docs today; this one would
  have caught RV-12 and RV-13.
- [ ] **RV-51** (S–M) — show config errors in the app. `Config::load`
  (`src/config.rs:273`) reports them on stderr only, so a user who starts
  Litty from the Dock never learns that a line was skipped.
- [ ] **RV-52** (M) — fuzz the image, VT and regex parsers, and add tests that
  bound their cost. Today there are a few seeded random tests and some limits
  (regex scan time, placement count), but none for the cost of an image
  command or for nesting depth: the class of RV-03, RV-05 and RV-30.
- [ ] **RV-53** (S–M, Linux) — show update progress. `show_progress_dialog` is
  empty in `src/platform/linux/dialog.rs:3`, so checking for and installing an
  update gives no sign of progress.
- [ ] **RV-54** (S) — `README.md:30` promises full Unicode support, while
  ISSUE-033 records that Devanagari and some combining marks are not shaped.
  State the limit, or link the issue.

## Ideas, not scheduled

Not defects: missing `command`, `env` and config-include keys; remote control;
iTerm2 images (OSC 1337) and Kitty notifications (OSC 99); XTVERSION, the title
stack (`CSI 22/23 t`), DECSTR, DECKPAM and mode 2048.

## Done log

| Date | What | Result |
| --- | --- | --- |
| 2026-12-22 | Review of `c8682ff`: four reviewers plus a challenge pass | 2 High; no remote code execution or memory corruption found in the parts read |
| 2026-12-22 | `cargo check` (macOS, Linux target), `cargo clippy --all-targets -- -D warnings`, `git diff --check` | Clean |
| 2026-12-22 | `cargo test --no-fail-fast` (macOS) | 1,051 passed, 0 failed, 17 ignored; `native_activation` passed |
| 2026-12-22 | Release build (macOS) | 2,438,048 bytes |
| 2026-12-22 | `+bench-stress`, `+bench-features`, 3 runs each | Passed |
| 2026-12-22 | `+bench-perf`, 3 runs | Passed 1 of 3 at load 22–33, see RV-24 |
| 2026-12-22 | Second pass over all items: code re-read, encoder and image costs re-run, macOS key layouts queried | RV-24 closed; numbers or scope corrected in RV-03, -04, -05, -07, -15, -28, -31, -36 |
| 2026-12-22 | `+bench-perf` again, 3 runs at load 8 | Passed 3 of 3; 660k–759k lines/s |
| 2026-12-22 | Added group 13 (RV-50 to RV-54) after checking each against the code | 5 improvements, not started |
