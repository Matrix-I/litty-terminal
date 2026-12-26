# Project review — backlog (2026-12-22)

Tracks what the whole-project review of `c8682ff` (v0.15.2) found: what to do
first, and what is done. Four independent reviewers covered code quality,
architecture, features and performance; a fifth pass challenged their
findings and looked for what they missed.

**Next up:** RV-155. RV-89 is dropped: the maintainer judged it not worth the
effort.
**State:** the maintainer releases items for fixing one by one. Merged up to
#330: all items up to RV-154, except those above and RV-44 to RV-49, which were
removed. RV-24, RV-55 and RV-56 are closed as not a fault.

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
| 1 | Keyboard on non-US layouts | High | S–M | 2 | 2 |
| 2 | Bounded image and colour work | Medium | M | 7 | 7 |
| 3 | Linux shader drift | Medium | S–M | 3 | 3 |
| 4 | Docs match reality | Medium | S | 6 | 6 |
| 5 | Terminal protocol gaps | Medium | S | 2 | 2 |
| 6 | macOS IME position | Medium | S–M | 1 | 1 |
| 7 | Release gates | Medium | S | 2 | 2 |
| 8 | Privacy: history and AI | Medium | S–M | 25 | 24 |
| 9 | Performance guards | Medium | S–M | 5 | 5 |
| 10 | Structure and small features | Medium | S–M | 5 | 5 |
| 11 | Low priority | Low | S–M | 86 | 85 |
| 13 | Improvements | — | S–M | 5 | 5 |

## Decisions

- [x] **D1** — RV-02: what does Option do by default on macOS, type the
  layout's character or act as Meta? Proposed: type the character, plus a
  `macos-option-as-alt` key (`true`, `false`, `left`, `right`, as in Ghostty).
  Decided 2026-12-22 (maintainer): as proposed; the default is `false`.
- [x] **D2** — RV-18: when the Linux binary passes 5,000,000 bytes, shrink or
  drop `naga` (custom shaders, about 1.4 MB), or raise the budget?
  Not needed (2026-12-23): shrinking `naga` with `opt-level = "s"` was enough.
- [x] **D3** — RV-16: answer an OSC 52 read with an empty reply, or stop
  advertising `Ms`? Reading the clipboard stays refused either way.
  Decided 2026-12-24 (maintainer): answer with an empty reply.
- [x] **D4** — RV-20: when a deleted entry belongs to another shell's history
  file, only report it, or delete it there too? Editing only the active
  shell's file was a deliberate choice (`docs/plans/0.5.0.md`).
  Decided 2026-12-23 (maintainer): only report it.

## 1. Keyboard on non-US layouts

- [x] **RV-01** (High, S, both platforms, code + run) — Ctrl+letter sends
  nothing on a non-Latin layout (Russian, Greek, Hebrew, Arabic), so Ctrl+C
  cannot interrupt a program. `encode` in `src/keymap.rs:611` accepts only
  ASCII and returns `None` otherwise. The macOS system layouts give U+0441,
  U+03C8, U+05D1 and U+0630 for the C key, so all four are affected.
  Fix: fall back to the key's US position (`us_layout_char`,
  `src/keymap.rs:1016`). Test-plan case C-24 covers this and was never run;
  check there whether Linux Ctrl+Shift shortcuts fail the same way.
  Merged 2026-12-22 (#200). Real key presses on a foreign layout are still a
  manual check.
- [x] **RV-02** (High, M, macOS, code + run) —
  Option+letter works neither as Meta nor as text: `encode` prefixes ESC to
  the composed character (`src/platform/macos/native/events.rs:198`,
  `src/keymap.rs:624`). US Option+B sends `ESC ∫`; German Option+L sends
  `ESC @`, so `@` cannot be typed at a prompt. The system layouts confirm
  those characters. Dead keys are fine.
  Merged 2026-12-22 (#200). Real key presses on a foreign layout are still a
  manual check.

## 2. Bounded image and colour work

- [x] **RV-03** (Medium, M, code + run) — Kitty `a=c` composes a whole image
  under the grid lock with no limit (`src/terminal/graphics/animation.rs:186`;
  lock per 8 KB chunk, `src/terminal/pty.rs:154`). 55 ms per command for a
  4096x4096 image (up to 246 ms on a loaded machine) and hundreds fit in one
  chunk, so hostile output can freeze every window.
  Fix: a pixel budget, or compose off the lock through `ImageJob`.
  Merged 2026-12-23 (#205): `a=c` and `a=f` compose off the lock, without a
  pixel budget. A flood still keeps its own pane busy.
- [x] **RV-04** (Medium, S–M, code + run) — every scrolled line rescans all
  images x placements while any image is in scrollback
  (`src/terminal/grid/storage.rs:246`, `src/terminal/graphics/store.rs:248`).
  0.12–0.18 ms per line at 1,024 images; affects normal use with many sixel
  plots.
  Fix: prune only when the first retained line passes a placement's end.
  Merged 2026-12-23 (#204): the search runs only after a removal, or when an
  image may have lost its last placement.
- [x] **RV-05** (Medium, S, code + run) — a 20-byte sixel costs 14 s of CPU
  (38 s on a loaded machine): near the pixel cap the canvas grows one column
  at a time (`src/terminal/graphics/sixel.rs:156`). Only that pane stalls.
  Fix: grow geometrically up to the cap.
  Merged 2026-12-23 (#202).
- [x] **RV-06** (Low, S–M, code) — each OSC 4 that changes a colour scans the
  whole scrollback (`src/terminal/grid/colors.rs:322`).
  Fix: collect the pairs and apply them once per chunk.
  Fixed 2026-12-24 (`fix/palette-scan`). OSC 4 / 104 sequences that follow
  each other directly are applied in one scan. Left: any other byte between
  two of them still costs a scan each.
- [x] **RV-118** (Low, S, code) — one OSC 4 that sets more than 7 colours
  applies the first 7, as `vte` keeps 16 parameters and drops the rest; an
  index set twice in one sequence leaves the text on screen at the first
  colour (`osc4`, `src/terminal/grid/colors.rs`).
  Fixed 2026-12-24 (`fix/osc4-many`). This also keeps what was cut off OSC
  104, titles, notifications and links. OSC 7 followed with RV-137.
- [x] **RV-119** (Medium, S, run) — vte could be inside a string that `Grid`
  did not know about, so `MAX_OSC_BYTES`, the timeout and the discard of a
  cancelled string did not apply and vte's buffer grew without limit: after
  `ESC`, a C0 control (or DEL, or an 8-bit byte), `]`; after an APC that
  interrupted an OSC; `ESC ]` that interrupted an APC
  (`feed_byte`, `src/terminal/grid/mod.rs`).
  Fixed 2026-12-24 (`fix/osc-escape`); nothing left.
- [x] **RV-123** (Low, S, code) — an APC cancelled by clearing the screen, by
  the 5 s timeout or by the 64 MiB limit is forgotten, so what is left of it
  is printed as text (`feed_byte`, `src/terminal/grid/mod.rs`;
  `clear_screen_and_history`, `viewport.rs`).
  Fixed 2026-12-24 (`fix/apc-tail`). The rest is dropped up to `ESC`, CAN or
  SUB, as for an OSC, and so is the chunked transfer. Clearing the screen
  again ends the discard, of an APC or an OSC. Left: after a stall, output
  before the first `ESC` or clear is dropped; an OSC is only discarded once
  the timeout or limit has been seen, at every 1024th byte; clearing between
  two chunks keeps the transfer.

## 3. Linux shader drift

- [x] **RV-07** (Medium, S, code) — `shader.spv` is older than `shader.wgsl`,
  so with two or more tabs v0.15.2 draws Linux tab pills up to 3 columns off
  their titles and click targets (recomputed for 60–240 columns). Already in
  `ROADMAP.md` (Verification debt); tick both.
  Rebuilt 2026-12-22; not drawn on Linux yet.
- [x] **RV-08** (Medium, S–M, code) — nothing ties the two files together:
  no build or CI step parses the WGSL or compares the outputs.
  Fix: `naga` (`wgsl-in`) as a dev-dependency and a test that validates each
  WGSL file and compares it with the checked-in SPIR-V. Do it with RV-07.
  Fixed 2026-12-24 (`test/shader-check`). `render::shader_tests` rebuilds all
  three files in every `cargo test` and compares bytes. `shader.metal` is
  outside this check.
- [x] **RV-135** (Low, S, code) — `shader.wgsl` and `image.wgsl` do not say how
  their `.spv` files are generated; only `premultiply.wgsl` does (tool,
  version, options). Found after RV-07 and RV-08.
  Fixed 2026-12-24 (`fix/misc-small`). Both files name naga 30.0.2 and its
  options; the checked-in `.spv` files were rebuilt outside the repository and
  are byte-identical. A test checks this since RV-08, which also moved the
  options from the WGSL headers into it.

## 4. Docs match reality

- [x] **RV-09** (Medium, S) — `README.md:36` says the features run stably on
  Linux; `ROADMAP.md:61` says Linux is not yet stable.
  Fixed 2026-12-24 (`docs/match-reality`).
- [x] **RV-10** (Medium, S) — `README.md:12` claims about 4 ms latency and
  120 Hz; `performance.md` records 6.6–7.1 ms p50 under load (3.1–3.6 ms
  idle) and ISSUE-003 records 60 fps scrolling. `README.md:20` says 58 / 20 MB;
  the last measurement is 76 / 30 MB.
  Fixed 2026-12-24 (`docs/match-reality`). Left: ISSUE-003, 120 Hz scrolling
  is not measured.
- [x] **RV-11** (Low, S) — `docs/development/architecture.md:21`,
  `docs/guide/features.md:3` and `src/main.rs:1` still describe `wgpu` and
  `winit`, both removed. The architecture page also omits the layers.
  Fixed 2026-12-24 (`docs/match-reality`).
- [x] **RV-12** (Medium, S) — `docs/guide/configuration.md:56,121` documents
  `confirm-close-surface = running | never`; the parser rejects both
  (`src/config.rs:542`). Accept them as aliases or fix the page.
  Merged 2026-12-23 (#201): `running` is `true` and `never` is `false`.
  Closing a window by hand with `never` is still a manual check.
- [x] **RV-13** (Low, S) — `bell-audio-path` is documented as defaulting to
  System Glass but has no default, so `bell-features = audio` alone is silent;
  `bell-features = system` does nothing on Linux and the page does not say so.
  Merged 2026-12-23 (#232), with RV-50.
- [x] **RV-14** (Low, S) — undocumented: `+list-themes` and `+bench-*` in the
  CLI guide; four Ghostty keys accepted and ignored (`src/config.rs:638`;
  documented since #232);
  Ctrl+Cmd+F for macOS full screen; Linux shortcuts that shadow shell keys
  (Ctrl+Shift+-, and Alt+1..9 / Ctrl+6 with two or more tabs).
  Fixed 2026-12-24 (`docs/match-reality`); Ctrl+Cmd+F was already in
  `shortcuts.md`.

## 5. Terminal protocol gaps

- [x] **RV-15** (Medium, S, code) — REP (`CSI Pn b`) is ignored although the
  ncurses 6 entry for `xterm-256color` advertises it, so curses programs in a
  C/POSIX locale draw one character instead of a run. Affects Linux, SSH and
  Homebrew programs; the terminfo macOS ships has no REP.
  Merged 2026-12-23 (#208). Known limit: with autowrap off, one cell can stay
  empty at the last column.
- [x] **RV-16** (Low, S, **needs decision D3**, unconfirmed) — an OSC 52 read
  is dropped silently (`src/terminal/grid/perform.rs:419`) while XTGETTCAP
  advertises `Ms`; Neovim over SSH may wait for a timeout. Neovim not run.
  Fixed 2026-12-24 (`fix/osc52-read`), with D3: a read gets an empty reply. It
  echoes one valid target character at most, because Neovim matches no more.

## 6. macOS IME position

- [x] **RV-17** (Medium, S–M, code) — the candidate window does not follow the
  cursor: `set_ime_cursor_area` is a no-op
  (`src/platform/macos/native/window.rs:686`) and `firstRectForCharacterRange`
  returns the window frame (`src/platform/macos/native/view.rs:410`). The
  full-test backlog accepted this for the bars only; it affects the prompt
  too. Matters for Chinese, Japanese and Korean input.
  Merged 2026-12-23 (#203). The position given to AppKit was checked in the
  running app; a real input method is still a manual check.

## 7. Release gates

- [x] **RV-18** (Medium, S, **D2 only if shrinking fails**) — the Linux binary
  has 8,088 bytes left of its 5,000,000-byte budget and `release.yml` never
  checks it. Fail the job above the budget; try `opt-level = "s"` for `naga`.
  Fix on branch `fix/linux-binary-size`. Measured locally on 2026-12-23, not on
  a CI build (zig 0.17.1, cargo-zigbuild 0.24.1, rustc 1.100.1,
  `x86_64-unknown-linux-gnu.2.34`): `a409172` 5,069,440 bytes, with `naga` at
  `opt-level = "s"` 4,736,080. The same setup gives 4,990,000 for v0.15.2,
  whose CI-built asset is 4,991,912.
  Merged 2026-12-23 (#236): `release.yml` now fails either build job at the
  budget.
- [x] **RV-19** (Low, S) — the Linux release job runs no test on the binary it
  ships. Add at least a `--version` smoke run.
  Fixed 2026-12-24 (`fix/linux-small`): the build job compares `--version` with
  the version being released before the upload. The step runs for the first
  time at the next release tag.

## 8. Privacy: history and AI

- [x] **RV-20** (Medium, S, code) — deleting a history
  entry reports success when nothing was removed: `src/terminal/history.rs:287`
  discards the `false` result. Happens for an entry from another shell's file,
  and for a command zsh has not written yet. The entry, possibly a password,
  stays on disk and comes back.
  Merged 2026-12-23 (#206), with D4. Known limits are listed in the PR; two of
  them are RV-67 and RV-68.
- [x] **RV-21** (Low, S, code) — AI redaction misses JSON such as
  `"api_key": "..."`: the closing quote stops the match
  (`src/ai/redact.rs:285`).
  Merged 2026-12-23 (#209). The PR lists what is still sent; the worst of it
  is RV-69.
- [x] **RV-69** (Medium, S, run) — AI redaction takes an unquoted secret name
  for the value of the one before it, as in `{secrets: {password:"..."}}` or
  `token=abcd,secret:"..."`: it reports one removal and still sends the
  secret (`src/ai/redact.rs`).
  Merged 2026-12-23 (#214).
- [x] **RV-77** (Medium, S, run) — after the word `bearer`, the filter takes a
  secret's name for the token and sends its value: `token_type: bearer`, then
  `access_token: ...` on the next line.
  Merged 2026-12-23 (#215). The PR lists what is hidden in addition, and one
  rare shape of which it now keeps the end.
- [x] **RV-78** (Medium, S, run) — the second half of a key pair was sent:
  `AKIA...:<secret>` and `ghp_...:<secret>` lost only the first part.
  Merged 2026-12-23 (#219).
- [x] **RV-79** (Medium, M, run) — values written in less common ways were sent
  whole or in part: after `:=`, `=>` or `[`, in a YAML block, with an unclosed
  quote, and others. Merged 2026-12-23 (#221, #222). The guide lists what is
  covered.
- [x] **RV-80** (Medium, M, run) — when a long conversation was compacted, a
  secret in escaped quotes in the assistant's own reply was sent again.
  Merged 2026-12-23 (#220).
- [x] **RV-81** (Low, S, run) — a private key without its end line is sent when
  a `[REDACTED:...]` marker follows it (`redact_private_keys`). A key with both
  lines is sent too when such a marker stands between them.
  Fixed 2026-12-24 (`fix/ai-redaction-gaps`). Nothing left.
- [x] **RV-84** (Medium, S, run) — a private key is sent without its first line
  when the line limit cuts that line off: the limit comes before the redaction
  (`extract_scrollback_lines`, `src/terminal/grid/prompt.rs:76`), and the rest
  is not recognised.
  Merged 2026-12-23 (#225): in terminal output, an `END ... PRIVATE KEY` line
  without a start counts as a key. The PR lists what is still sent.
- [x] **RV-85** (Low, S, run) — the working directory goes into the system prompt
  without redaction, and so do the assistant's earlier replies in a follow-up
  question, while `docs/guide/ai-assistant.md` says that everything sent is
  filtered. Signed reasoning blocks must stay as they are.
  Fixed 2026-12-24 (`fix/ai-redaction-gaps`). Left: unsigned
  `reasoning_content`, which the guide names.
- [x] **RV-86** (Low, S, run) — a `BEGIN ... PRIVATE KEY` line without an end,
  even one only mentioned in prose, removes the rest of the conversation from
  the summary of a compaction (`redact_private_keys`). The quadratic time noted
  here before is gone since #225: 512 KB of such lines took 23 µs.
  Fixed 2026-12-24 (`fix/ai-redaction-gaps`). Left: a mention
  still hides the rest of its own message, and all up to an `END` line that is
  mentioned later.
- [x] **RV-87** (Low, M, run) — ordinary code is replaced without need, so the
  model misses it: `src/token.rs:12:5` in compiler output,
  `let token_count = 12345;`, `secretName:` and
  `automountServiceAccountToken: false` in YAML, and the text between two
  `&'static` after `token:`. Fix: leave numbers, booleans, types and file
  positions alone, without sending more secrets.
  Fixed 2026-12-24 (`fix/redact-precision`): the name and the value decide
  together, see the guide. Not done: the value of `secretName:`, which this
  item asks for, is still replaced, since it cannot be told from a password.
  Also still replaced: code right after a position, as `grep -n` prints it
  (`src/token.rs:12:pub fn token() {`), a line number alone (`token.rs:1234`),
  `null` and `None`, types of the project itself (`token: Token`), a type name
  without punctuation (`password: String` at the end of a line), and a number
  followed by more text without a space (`max_tokens=4096,n=1`).
- [x] **RV-88** (Low, M, run) — secrets in these forms are still sent. Not named
  in the guide: a secret before its key id, `KEY%3Asecret`,
  `$config['password'] = '...'`, `define('DB_PASSWORD', '...')`, triple quotes;
  in a compacted chat also quotes escaped twice, and a name and its value in
  separate blocks. Named there: names with a space (`API KEY = ...`), two joined
  strings that both hold a space, and what follows a literal `\n`, `\r` or `\t`
  in some values. Fix the common ones, name the others in the guide.
  Fixed 2026-12-24 (`fix/ai-redaction-gaps`). Left, in the
  guide: joined strings, literal `\n`, `\r` and `\t`, quotes escaped twice, a
  name and its value in separate blocks, a secret before a GitHub token.
- [ ] **RV-89** (Medium, S, run) — a private key pasted into a zsh command line
  that is taller than the pane is sent without its first line: zsh hides the
  top of the line, and the command is read from the grid (`full_prompt_input`,
  `src/terminal/grid/prompt.rs`). With an AI suggestion pending it goes into
  the history and the next request (`record_execution`, `continuation_query`
  in `src/ai/mod.rs`). Run with zsh 5.9: 21 of 25 key lines in a 24-row pane.
  bash and fish were not tried. The guide names it as not covered.
  Dropped 2026-12-23 by the maintainer: not worth the effort.
- [x] **RV-130** (Low, S, code) — fish can have two history files (under
  `$HOME` and `$XDG_DATA_HOME`). When a read error hides whose one of them is,
  a deletion edits the other and then says "Unable to save", although the
  entry left that file (`delete_command` returns `unknown` after the edits;
  `history_files_of`, `src/terminal/history.rs`).
  Fixed 2026-12-24 (`fix/history-small`): when an error follows after the command
  left one file, the alert says that, and that another file may still have it.
  Left: a file that is not the running shell's and cannot be read is not
  mentioned.
- [x] **RV-131** (Low, S-M, code) — ksh93 entries in the history popup start
  with NUL bytes and a record of several lines is split: the file is read line
  by line (`parse_history_file_dedup`, `split_line_entries`,
  `src/terminal/history.rs`). The "still elsewhere" check of a deletion splits
  the same way, so it can miss the command. Such files stay uneditable
  (RV-92).
  Fixed 2026-12-24 (`fix/history-small`): records are read whole, and the command
  numbers between them are skipped. The format was checked against what macOS'
  `/bin/ksh` (93u+) writes. Left: mksh files are still read line by line.
- [x] **RV-132** (Low, M, run) — AI redaction, what RV-104 and RV-87 leave.
  These are sent: `API key: str = "..."` (spaced name with a type),
  `password!: string = '...'` (TypeScript), `password: str = (b"...")` and
  `= *b"..."`, and the value in `password=[REDACTED:secret]"..."`, which was
  sent before RV-104 too (`src/ai/redact.rs`). No test tells `redact_first`
  from the next step in `redact_texts` (`src/ai/mod.rs`).
  Fixed 2026-12-25 (`fix/redact-older-forms`): a last rule hides the string in
  the first four forms, also after `password?:`. It only adds to what the others
  hide. A test tells `redact_first` from the next step. Left, in the guide: the
  string behind a marker, which looks like the argument of a call whose name was
  hidden (`token = [REDACTED:secret]"NAME")`). Hiding it took harmless strings of
  code, and values that a compaction hides were sent.
- [x] **RV-133** (Low, M, run) — AI redaction, older forms that are sent also
  outside compaction, found in the reviews of RV-125 and RV-126: a YAML block indented
  with a tab; a block whose name is not first on its line (`-p 'token: |`);
  lists and blocks written with a literal `\n` in a string (`printf`,
  `curl -d`); text that a comma joins behind an AWS secret; a block inside a
  quoted value (`SECRET_YAML="password: |`); a list of words without quotes and
  a bash array, each over several lines; items of plain
  words in a YAML sequence below its name; a value after a shell line continuation (`--token=\`). A made-up case:
  after an AWS key id, text between two `[REDACTED:...]` markers in one word
  is kept (`src/ai/redact.rs`).
  Fixed 2026-12-25 (`fix/redact-older-forms`): one last rule for the lines below a
  name covers blocks whose name stands behind a quote (`-p 'token: |`), closed lists
  and bash arrays over several lines, line continuations, and the same with a
  literal `\n`. Left, in the guide:
  - blocks indented with tabs, which YAML does not allow: with a marker for a line
    of several words, a compaction sent the value of the name below, which main
    hides there
  - a block inside the quoted value of a secret name: that value is replaced to
    the end of its line, and the name in it goes too
  - items of plain words in lists, arrays and sequences, which can be names of
    secrets; those that look generated are hidden (RV-143)
  - text that a comma joins behind an AWS secret: it can be the next column of a
    CSV file
  - text between two markers after a key id, which needs typed markers
  - odd shapes, about 21 of 40 million generated cases in the review, such as
    `tokens: [\n  FK11ab12]FK14a1b2c3=FK15ab12` with a literal `\n`: a compaction
    sends a value that it hid before this change. In the cases that were read, the
    live turn had already sent it. The same for a block value in tool-call arguments
    that ends in `=` and also holds a `]`, with a quoted string behind the block
- [x] **RV-141** (Medium, S, run) — a heading that ends in a secret name takes
  the name below it for its value, and the real value is sent, in live text too:
  `Secrets:`, an empty line and `**API_TOKEN**: FAKE1234` become
  `[REDACTED:secret] FAKE1234`. The same for `setenv("token", FAKE12345)` and
  `token: str = FAKE1234` below such a line (rule 5 in `redact_assignments`,
  `src/ai/redact.rs`). This is ordinary README text.
  Fixed 2026-12-24 (`fix/heading-secret`): the value of a name that goes with the
  value of the name above it is hidden too, also on one line. Left, in the guide:
  names without a secret word (RV-143) and tables. Left when a chat is compacted,
  as before: several forms below a heading, mostly values in quotes in the
  arguments of a tool call (see RV-134).
- [x] **RV-143** (Low, M, run) — the values of a YAML map below a secret name are
  sent when their own names hold no secret word: `secrets:`, then an indented
  `db: FAKE1234`. The same for a list at the indent of the heading
  (`- name: db`), a value on the line below its member, and plain items
  (`- FAKE1234`). A first attempt in RV-141 was taken out: it hid the text up to
  a name in a member and with it that name, so that values hidden before were
  sent (`settings.py: |` with `app.config['SECRET_KEY'] = '...'` in the block;
  `owner: O'Brien, cfg['token'] = ...`; `a: &'static str = "...", b['token'] =
  "..."`), it was quadratic on repeated quotes, and it hid harmless values
  (`imagePullSecrets:` with `- name: regcred`, `tokenizer:` with `path: ...`).
  Fixed 2026-12-24 (`fix/yaml-secret-map`): a last pass hides the values of the
  members below such a name, and list items that look generated. It only adds to
  what the other rules hide: it keeps quotes and skips a value in which another
  rule could start, since a chat that is compacted is read again. The strings of
  a list that starts with a comment (from RV-133) are hidden too. Left, in the
  guide: values with a quote, a backtick, a backslash or a name in them, several
  words after a member with a secret name, a value on the line below its member,
  items of plain words, and headings with an anchor or in a diff.
- [x] **RV-144** (Medium, S-M, run) — a name only in backticks is not known, with
  or without a heading: ``- `API_TOKEN`: FAKE1234`` is sent. This is common in
  READMEs. The same for `<b>API_TOKEN</b>: x` and `[API_TOKEN]: x`
  (`src/ai/redact.rs`).
  Fixed 2026-12-24 (`fix/backtick-names`): a name in backticks counts like a bold
  one, also with the colon inside (`` `API_TOKEN:` x ``), and a name inside the
  value of another one keeps its own value hidden. What stands before an
  assignment in a code span is hidden too: `` `token`: `curl -u x -H token=y` ``.
  Left, in the guide: names in double backticks, in HTML tags or in brackets,
  other characters around the name inside the backticks, `` `NAME` (string): x ``,
  `` "`NAME`": x ``, no blank after the `:` or `=`, values in double backticks,
  and a value that looks like the next name (`` `API_TOKEN`: mysecret123= ``).
  Hides less than before:
  - text with unbalanced quotes or backticks, or glued to a code span
  - a second value that was hidden only by accident, since the wrong name or
    quote matched: ``- `password`: `my token: abcd` or cfg[token] = `FAKE1234` ``,
    and ``  `API_TOKEN:` `token: abcd` [access key] = 'y' `` below `Secrets:`
  - below `Secrets:`, a code span that ends in a name and `:` (`` `x_secret:` ``),
    and on the lines under it `` _`token`_: `` and a value that ends in `token=`
  - only when a chat is compacted, a value that the live turn has sent already,
    before this change too: the line after a code span with an assignment or a
    name at its end (`` `API_TOKEN`: `export TOKEN=x` ``, then
    `` `DB_PASSWORD`=`y` ``), and `"API_TOKEN:" x` on the line after
    `` `password:` ``. The backtick that such a span lost hid the next line by
    accident
  Not reachable in the app: in arguments of a tool call that were not redacted
  before, y in ``  `API_TOKEN`: `export TOKEN=x` `` and ``  access key: `y` ``
  below `Secrets:` is sent, and main hides it. `compact` never gets such
  arguments: `redact_replay` cleans each reply before it is stored, arguments
  that are no valid JSON end the turn, and a session is only kept in memory.
  Three attempts to cover it each made live text be sent that main hides.
- [x] **RV-134** (Low, S-M, closed) — AI redaction, what RV-125 leaves in a
  compacted chat (`fix/redact-compact`): a value below `name:` in the arguments
  of a tool call is sent when its line also holds a secret name with a value of
  its own, and an empty line, a carriage return or a line break written as
  `\u000a` stands between the two. Not run on this commit.
  Below a heading (`Secrets:`) more is sent (run 2026-12-24; d391dc4 does the
  same). In the arguments of a tool call, when the line below is not indented,
  with or without an empty line between: `TOKEN="FAKEaa a1"`, `TOKEN: "..."`,
  `"token": "..."`, `**API_TOKEN**: "..."`, `` `API_TOKEN`: "..." ``,
  `token := "..."`, `secret key = '...'`, `define('DB_PASSWORD', '...')`,
  `setenv("token", x)` and `access key: x`. Below a second heading (`Passwords:`)
  it is the other way round: the value on the next line is sent when it is
  indented with spaces itself, and hidden when it is not. In replies and input
  objects too: `os.environ["TOKEN"] = "..."`, and `**password:** \"...\"` with
  escaped quotes.
  Closed 2026-12-25, not reachable in the app, no code changed: each form leaks
  only from text that was never redacted, and `compact` gets none of a tool call.
  Replies and tool calls are redacted by `redact_replay` before they are stored
  (`src/ai/mod.rs`), the query, scrollback, recorded commands and summaries by
  `redact`. The exception is the provider's own reasoning (`thinking` of Anthropic,
  `reasoning_content` of Chat): `redact_replay` leaves it as it came, so it reaches
  `compact` raw. It came from that provider. Live, all of the forms are hidden, and
  they stay hidden when the chat is compacted:
  `values_below_a_heading_in_a_tool_call_never_reach_the_provider`
  sends them through a mocked provider, the history and a compaction, and fails
  when `redact_replay` leaves the arguments as they came.
- [x] **RV-104** (Low, S, run) — two more forms of a named secret are sent: after
  a Python type annotation (`password: str = "..."`) and after a bold name in
  Markdown (`**password:** ...`). Found in the review of the RV-88 fix.
  An AWS secret is also sent when a named value or another name stands
  between it and its key id (`token="AKIA... and more" SECRET`,
  `SECRET aws_access_key_id=AKIA...`). Still to do in the same code: a test
  that fails when `redact_first` and `redact` are merged in `src/ai/mod.rs`,
  and the end of a `%3A` value at an encoded line break.
  Fixed 2026-12-24 (`fix/redact-precision`). Left, in the guide: a value in a
  fenced code block below its name, and one joined to a bold name
  (`**password**:...`). The test covers the merge in `redact_whole`; for the one
  in `redact_texts` a random search of 500,000 commands found no difference.
- [x] **RV-125** (Low, S, run) — a YAML block in the arguments of a tool call is
  sent when a chat is compacted: `token: |` and the value on the lines below. The
  pass over the encoded text takes `|` and the encoded line break for the value,
  so the decoded text no longer shows a block. The same for `>` and for a list
  that starts with `[` at the end of a line, and for a value below `name:` after
  an empty line, with CRLF or with `\u000a`. Older than RV-104.
  Fixed 2026-12-24 (`fix/redact-compact`): that pass leaves such a start to the
  decoded text, but not behind a secret name with a value on the same line
  (`TOKEN="password: |`), whose value ends with that line, nor when the line
  break above was replaced too. Left, in the guide: a value below `name:` in
  those three cases when its line also holds such a name. Hides less than before,
  found only in generated text: a string in triple quotes, or a line break typed
  as `\n`, near a second name in a block or below a name; a line below a name that
  starts with `=` or has a tab before its `:`; a second name joined to the value
  before it; and a name on a line below an AWS key id with joined text that opens
  the quoted value of another name (`TOKEN="AKIA...:x`, `password: |`).
- [x] **RV-126** (Low, S, run) — text joined to an AWS secret is sent, since the
  secret alone is replaced first: `{"password": correcthorse,<secret>, "id":
  "AKIA..."}` and `"secret": <secret>_hunter2x` in the arguments of a compacted
  tool call (hidden before RV-104), and `**password:** correcthorse:<secret>
  id=AKIA...` everywhere. Found in the review of the RV-104 fix.
  Fixed 2026-12-24 (`fix/redact-compact`), also for short text (`ab:<secret>`).
  Left, in the guide: text joined behind the secret by anything but `_`, `-`, `:`
  or `=`, since a removed string leaves the same marker and code often follows
  it, and a joined word that holds the keyword of a secret name.

## 9. Performance guards

- [x] **RV-22** (Medium, S–M, code) — `+bench-perf` and `+bench-stress` call
  `vte::Parser::advance` directly (`src/bench.rs:422,626`) while the app uses
  `Grid::feed_bytes` (`src/terminal/pty.rs:157`), so the release gate and the
  published lines/s do not cover the production path. Re-baseline the limits.
  Fixed 2026-12-24 (`fix/bench-production-path`). Left: new Linux limits; they
  are unchanged, nothing was measured there on the new path.
- [x] **RV-23** (Low, S, code) — a window covered while a frame is deferred
  keeps waking about 60 times a second until shown: the `sync_pending` timer
  is armed before the occluded check (`src/app/mod.rs:580`). May be one cause
  of ISSUE-010 (not verified).
  Fixed 2026-12-22 while measuring ISSUE-010.
- [x] **RV-24** (Low, S) — `+bench-perf` failed 2 of 3 runs on 2026-12-22 (PTY
  spawn 6.77 and 6.57 ms, limit 6; DSR in one run) at load 22–33. Closed, not
  a regression: the same binary passed 3 of 3 at load 8 (spawn 3.84–4.42 ms).
- [x] **RV-25** (Low, M) — idle CPU and closed-window RAM, both core
  invariants, have no automated check in CI or `scripts/pre-release-check.sh`.
  Fixed 2026-12-24 (`chore/idle-check`): `+bench-ram`, and so the pre-release
  script, checks both with every window closed. Two runs on macOS (release, load
  about 30): 29 and 32 MB, 0.001 s of CPU time in 30 s; `footprint` from outside
  showed 27 and 28 MB. Review follow-up: CPU time is also checked with one idle
  window, at most 0.002 s in the quietest of five 2 s slices (bursts from the
  pointer and keys reached 0.18 s in a 10 s total). Nine runs at load 3–16:
  quietest slice 0.000 s. With a temporary 60 Hz wake-up, four runs (with and
  without a redraw, load up to 137): 0.006–0.022 s, all failed. Left: not run in
  CI or on Linux (not tried; the Linux job has Xvfb and lavapipe, but the
  budgets are unproven there).
- [x] **RV-105** (Low, S, run) — `+bench-pty-throughput` streams already end
  lines with `\r\n` and go through a PTY with ONLCR, so the app gets `\r\r\n`
  while the parser-only figure (`grid_only_mb_s`) is fed `\r\n`; the comment
  on `generate` (`src/bench_throughput.rs`) is wrong. A fix moves the
  published figure.
  Fixed 2026-12-24 (`fix/bench-eol`): the streams are written with `\n` and
  both rates count the bytes the app receives. README and
  `docs/development/performance.md` publish no figure of this benchmark. Left:
  the figures were not re-measured (the benchmark opens a window).

## 10. Structure and small features

- [x] **RV-26** (Low, S, code) — pane removal exists twice with different
  focus rules (`src/app/tabs.rs:298`, `src/app/user_event.rs:36`), so closing
  by shortcut and by `exit` focus different panes. Fix: one `Tab::remove_pane`.
  Fixed 2026-12-24 (`fix/pane-close-focus`). Left: a manual check in the app.
- [x] **RV-27** (Medium, S) — no bindable `toggle_fullscreen` action, and no
  way to enter full screen from Litty on Linux.
  Merged 2026-12-23 (#211), F11 on Linux. Checked under Openbox and sway in a
  container; entering and leaving with the action on macOS is still a manual
  check.
- [x] **RV-28** (Medium, M, code) — `src/platform/{macos,linux}/activation.rs`
  are near copies of security-sensitive code (1,001 identical lines out of
  1,057 and 1,184); a fix can reach one and miss the other. Move the body into
  the existing `src/platform/activation.rs`, keep the OS primitives.
  Fixed 2026-12-24 (`fix/activation-shared`). Left: a run of the tests on Linux.
- [x] **RV-29** (Low, S, code) — the OSC 7 host is ignored
  (`src/terminal/grid/control.rs:144`): after `cd /etc` over SSH, a new tab
  opens in the local `/etc`. Accept only an empty or local host.
  Fixed 2026-12-24 (`fix/osc7-remote-host`). Left: a check in the app over a
  real SSH session.
- [x] **RV-94** (Medium, S, macOS, run) — custom shaders do not compile on
  macOS: Metal reports "unknown type name 'out'", also for both files in
  `examples/shaders/`. `wrap` puts the user's GLSL into the Metal source as it
  is, besides the translated copy (`src/render/postfx.rs:107`). The test
  `shadertoy_shaders_compile` never calls the Metal compiler. Found by the QA
  run of RV-50.
  Merged 2026-12-23 (#233): simple shaders and both example files work again.
  Many ordinary Shadertoy shaders still do not compile; `ROADMAP.md` has the
  open item. The look of a real window was not checked.

## 11. Low priority

Take these when working nearby.

- [x] **RV-30** (S, run) — a pasted find regex nested about 20,000 deep
  overflows the stack and aborts the app (`src/terminal/regex_lite/syntax.rs:285`).
  Merged 2026-12-23 (#210): patterns nested over 250 groups are refused.
- [x] **RV-31** (S, unconfirmed) — the PTY master is inheritable until exec is
  confirmed (`src/terminal/pty.rs:1052` to `:1218`). Ordinary spawns only;
  the strict path already sets close-on-exec.
  Fixed 2026-12-24 (`fix/pty-inherit`). Confirmed for master and slave; both
  are now close-on-exec from creation on macOS and Linux, as are the copies
  for the I/O threads. Both are also kept above 2, in case 0 to 2 are free
  when the pane is spawned: `dup2(n, n)` would keep close-on-exec and the
  shell would lose that stream. Left, macOS only: no `pipe2`, so the
  exec-status and shutdown pipes stay inheritable between `pipe` and `fcntl`;
  and a shell can inherit a descriptor that another thread opens without
  close-on-exec between the `/dev/fd` listing and `fork`. The Linux path is
  only compiled, not run.
- [x] **RV-32** (M, code) — opening a window after a config edit recolours the
  older windows until they are focused (`src/app/window.rs:60`).
  Fixed 2026-12-24 (`fix/config-reload`). Left: no test for a window that
  fails to open.
- [x] **RV-33** (S, code) — a config reload does not clamp `font-size` to 6–72
  as a new window does (`src/app/window.rs:549`).
  Fixed 2026-12-24 (`fix/config-reload`). Nothing left.
- [x] **RV-34** (S, code) — the OSC 7 emitters in `src/shell/` encode spaces
  but not `%`, so a directory named `a%41` is reported as `aA`.
  Fixed 2026-12-24 (#249): the zsh, bash, fish and elvish scripts encode `%`,
  `;` and space, and the grid joins an OSC 7 that was split at `;`. Left: the
  elvish script has no test.
- [x] **RV-35** (S, unconfirmed) — the fish script may not remove Litty's
  entry from `XDG_DATA_DIRS` (`src/shell/litty-integration.fish:9`).
  Fixed 2026-12-24 (#249): before fish 4.10 the variable is one string, so the
  entry was not found; the script now splits and joins it. Nothing left.
- [x] **RV-36** (S, code) — Linux `toggle_secure_input` shows a lock in the
  title although nothing is secured (`src/app/actions.rs:165`). Only if the
  user binds it; the guide calls it a macOS action.
  Fixed 2026-12-24 (`fix/linux-small`): on Linux the action does not apply, so
  the key goes to the shell, as for the native tab actions. Not tried on a
  Linux desktop.
- [x] **RV-37** (S, code) — small allocations on event paths: redraw list
  (`src/platform/macos/native/app.rs:356`), pane rectangles per mouse event
  (`src/app/pointer.rs:50`). No test counts allocations in `render_panes`.
  Fixed 2026-12-24 (#268): the redraw list and the pane rectangles in
  `pointer.rs` reuse their buffers; `render_panes` has an allocation test
  (macOS) and was already clean. Left: the pointer functions have no test
  (`State` needs a window), and `window_event.rs`, `tabs.rs` and `window.rs`
  still build the rectangle list on some events.
- [x] **RV-38** (M, code) — with a full glyph atlas, each new glyph rebuilds
  all rows (`src/render/renderer/frame.rs:172`).
  Measured 2026-12-24 (release, Apple M6, one pane of ASCII, a frame adding
  one new glyph, 512 px atlas; CPU time from the acquired drawable to the
  uploaded instances, without encode, submit or the wait for a drawable; best
  of 50, range over 2 or 3 runs on a loaded machine): 80x24 takes 13-49 us
  with room left and 19-65 us with a full atlas; 200x60 takes 7-20 us and
  79-186 us. Not measured: CJK, emoji or ligature screens, splits, Linux.
  Fixed 2026-12-25 (`fix/atlas-full-rebuild`): a slot no row has used since
  every row was last built is taken without a rebuild, and a rebuild keeps the
  glyphs that rows show. 200 frames with one new wide glyph each, on a full
  atlas (28 px font, one pane): 200 rebuilds before, 0 or 1 after; best frame
  of 5 runs, before and after: ASCII 80x24 19-38 and 7-12 us, 200x60 82-368
  and 9-40 us; CJK 80x24 36-58 and 13-16 us, 200x60 131-150 and 17-18 us.
  Whole lines of new CJK glyphs gain little: drawing them takes most of the
  time. Also fixed: scrolling by part of a row to or from a whole one left the
  row below the pane, or the divider there, undrawn. Not measured: emoji,
  ligatures, splits, Linux.
- [x] **RV-151** (Medium, S, run) — output that changes a row in place is not
  redrawn while the user is scrolled back a little: a progress bar still in
  view keeps its old text. The changed rows are counted on the live screen,
  but the renderer read them as rows of the view
  (`src/render/renderer/frame.rs`).
  Fixed 2026-12-25 (`fix/atlas-full-rebuild`): the renderer allows for the
  scrolled rows when it reads them (`display_row_dirty`,
  `src/terminal/grid/storage.rs`). Not tried in the running app.
- [x] **RV-39** (S, code) — a blocking `is_dir` on the UI thread
  (`src/tab.rs:47`) can freeze the app on a dead network mount.
  Fixed 2026-12-24 (`fix/dead-mount`): the pane directory and hovered paths
  are checked on a worker thread per pane. Waits on the UI thread: 5 ms in all
  per title refresh, hover event or inspector frame, only for a question just
  sent (a hung one is not waited for again); up to 100 ms each time the user
  asks (new tab, split, window, AI request, link click, also a click where
  the hover found no link in time). A late answer is used only by a refresh
  asking the same question within 2 s, never by a user action, and nothing
  redraws for it. While a directory is unconfirmed, macOS shows no document
  icon. Not tried
  on a real dead mount. Still blocks: a new tab in a dead directory, about 2 s
  (the exec wait); a click on a path (`src/platform/process.rs`); `+reuse`
  from a dead directory; on macOS, AppKit's `stat` of the window's document
  path if the mount dies after the probe confirmed it.
- [x] **RV-110** (Low, S, run) — what the review of RV-39 left, all on a slow
  but living mount: a split loses the directory the OS gave when the check
  after it takes over 100 ms (`resolve_cwd`, `src/tab.rs`: skip the check for
  `os_cwd`); the macOS document icon can stay away or blink when a check takes
  over 5 ms (`src/app/window.rs`: ask once per refresh); a click on a link can
  wait twice (`src/app/window_event.rs`: ask for the directory only for a
  relative path).
  Fixed 2026-12-24 (`fix/slow-mount-rest`). What is left is RV-117.
- [x] **RV-117** (Low, S, run) — what the review of RV-110 left on a slow
  mount: with the inspector open the document icon still never comes, because
  the inspector's question takes the late answer (`src/app/inspector.rs:14`:
  read `cached_cwd`; a hover over a relative path does the same); a split still
  waits 100 ms for a check that cannot change its result, and a second split
  or one right after a refresh gets no OS directory (`os_cwd`, `src/tab.rs`:
  do not check); a new tab without an OSC 7 report loses it to a slow check. A
  split from a program in a dead directory can now hold the UI for about 2 s,
  as a new tab there does. No test covers the call in `window_event.rs`.
  Fixed 2026-12-24 (`fix/slow-mount-leftovers`): a late answer now serves every
  refresh that asks its question for 2 s, so the inspector and a hover no
  longer use it up (reading `cached_cwd` instead would leave the inspector
  without a directory where a shell-set title means nothing else asks); a
  split, and any user action without an OSC 7 report, asks the OS alone on its
  own thread, with no check. Left: the 2 s in a dead directory are the new
  shell's spawn (the child's `chdir`, waited for by `wait_exec`,
  `src/terminal/pty.rs`), for a split as for a new tab, also one without a
  report. After a `cd` without a report on a slow mount the title or the
  inspector may show the old directory for those 2 s. Not tried on a real
  dead mount.
- [x] **RV-40** (M, closed) — rendering waits for vsync on the main
  thread on macOS and X11, up to one refresh. Overlaps ISSUE-003 / D8.
  Closed 2026-12-25 (maintainer), a deliberate trade-off, no code changed: under
  steady output the main thread can wait in `nextDrawable`
  (`src/render/backend/metal/surface.rs`), since a window has two drawables to
  save 8-15 MB (`docs/plans/0.10.0.md`). The grid lock is not held meanwhile.
  Not measured: the delay of a key while output streams. ISSUE-003 stays open.
- [x] **RV-41** (S) — two base64 decoders (`src/terminal/grid/control.rs:165`,
  `src/terminal/graphics/kitty.rs:336`).
  Fixed 2026-12-24 (#266): one decoder in `src/terminal/base64.rs`; OSC
  payloads keep their 1 MiB cap and reject spaces before it. Nothing left.
- [x] **RV-42** (M) — benchmark code sits in the production event loop
  (`src/app/mod.rs`), and there is no library target, so
  `tests/native_activation.rs` recompiles every module.
  Fixed 2026-12-25: the benchmark state, window setup, `about_to_wait` steps
  and in-app entry points moved to `BenchState` in `src/app/gui_bench.rs`. The
  library target stays descoped (`docs/plans/0.13.0.md`, "Optional lib
  target"; `docs/plans/2026-11-01-layered-layout.md`, "not now"), so the test
  still recompiles every module. Left: the `+bench-ram` scenario actions stay
  in `src/app/user_event.rs`, and the normal start's `run` in `mod.rs`.
- [x] **RV-43** (S) — three tests assert wall-clock limits and may flake under
  load: `src/terminal/pty.rs:2111`, `src/platform/clipboard.rs:399`,
  `src/ai/http.rs:242`. None was seen failing.
  Fixed 2026-12-24 (#267): each test now uses a peer that never reads, closes
  or answers, with a 60 s give-up. Left: other tests still have shorter limits
  (1 s in `protocol_reply_retries_stalled_queue...`, 450 ms production
  deadline in the clipboard helper test, 3 s in the clipboard write test).
- [x] **RV-55** (S, code) — a program with Kitty flag 1 but not 4 gets
  `CSI 1089;5u` for Ctrl+C on a Russian layout and cannot tell which key it
  was.
  Closed 2026-12-24, not a fault: the Kitty protocol says "the codepoint used
  is always the lower-case (or more technically, un-shifted) version of the
  key" and gives the base layout key only under flag `0b100`; kitty's
  `kitty/key_encoding.c` sends the layout's key with disambiguation on
  (<https://sw.kovidgoyal.net/kitty/keyboard-protocol/>).
- [x] **RV-56** (S, code) — Alt-only chords on a non-Latin layout send `ESC` and
  the layout's letter (`Alt+С`).
  Closed 2026-12-24, not a fault: Ghostty (`legacyAltPrefix`,
  `src/input/key_encode.zig`) and Alacritty (`src/input/keyboard.rs`) send
  `ESC` and the layout's text, as xterm does ("the character itself preceded
  by ESC", `metaSendsEscape` in its manual). Only kitty sends the Latin letter
  of the base layout.
- [x] **RV-57** (M, code) — a key that types ASCII punctuation on a non-Latin
  layout is not mapped to its Latin letter (Greek `Q` types `;`, Hebrew `Q`
  types `/`) in Linux chords, nor in Cmd chords and Shift levels (macOS Arabic
  `Shift+P` types `[`). With Ctrl on macOS it works: the key event carries the
  layout's own control code. The other events carry nothing that tells such a
  key from a real punctuation key.
  Fixed 2026-12-24 (`fix/layout-keys`): Linux only. The backends tell what the
  C key types in the active layout (`KeyInput::layout_c`), so punctuation on a
  letter position of a non-Latin layout is its letter. macOS needs no change:
  `UCKeyTranslate` on the system Greek, Hebrew and Arabic layouts gives the
  Latin letter with Cmd held, and Ctrl has the control code. Left: `Alt`
  chords (RV-56); not run on Linux, and no real key presses on either system.
- [x] **RV-58** (S, code) — letter keys of rare scripts that type marks from
  U+2C00 up (some of Pahawh Hmong, Osage, Syriac, Wancho) keep the mark.
  Fixed 2026-12-24 (`fix/layout-keys`): the macOS layouts type U+16B30-16B36
  (Pahawh Hmong) and U+1E2EE (Wancho); Osage (U+0358) and Syriac (U+0330)
  keys type combining diacritics, below U+0370. All these blocks now count.
- [x] **RV-59** (S, code) — the find box types the letter of an unmapped Alt
  chord (Linux, and macOS with option-as-alt; `src/app/search_ui.rs`).
  Fixed 2026-12-24 (`fix/ime-input`): as in the history popup, the letter is
  not typed and the chord's shortcut runs. Left: `Alt+Space` still types a
  space there (the history popup does not), and a `text:` binding on an Alt
  chord writes nothing while the box is open.

Found while fixing RV-03, RV-04, RV-05, RV-17 and RV-20:

- [x] **RV-60** (S, run) — a sixel without a size hint is refused when its
  padded canvas passes the pixel cap, although the image is under it
  (5000x2052, 3000x4098). With a hint it is accepted
  (`src/terminal/graphics/sixel.rs`).
  Fixed 2026-12-24 (`fix/image-store`). Left: nothing.
- [x] **RV-61** (unknown, run) — 60,000 sixels drawn over each other at one
  position peak at about 1.46 GB, then drop to about 270 MB when idle. Same
  before and after RV-04; the cause was not investigated.
  Fixed 2026-12-24 (`fix/image-memory`): textures of images the store had
  already dropped stayed for 60 frames or 5 s. Offscreen renderer, 60,000
  sixels of 100x60: footprint peak 2,275 MB (961 MB in 41,984 textures, 23 MB
  in the store), now 185 MB. 6,000 of 600x360: 3,750 MB, now 309 MB. Left:
  the heap kept when idle (RV-96). The running app was not measured, and the
  size of the original sixels is not known.
- [x] **RV-62** (S, code) — storing a decoded image copies it once under the
  grid lock (`Store::insert`), about 0.65 ms for 4096x4096. Build the `Arc` in
  the image job.
  Fixed 2026-12-24 (`fix/image-store`). Left: the lock time was not measured
  again.
- [x] **RV-63** (S, code) — `prune_dead_virtuals`
  (`src/terminal/grid/images.rs`) scans the whole history.
  Measured 2026-12-24 with 4,166 history rows full of placeholders: one
  linefeed takes 0.84 ms with 1 virtual placement, 8.5 ms with 1,024. No cost
  without virtual placements. An exact and bounded fix counts the references
  per history row (about 150 lines; push, evict, reflow, recolour, clear).
  Fixed 2026-12-24 (`perf/virtual-refs`), without reference counts: an
  eviction scans at most once per history's worth of rows, so a dead placement
  can live that much longer. Left: the one linefeed that scans still takes as
  long as measured above; wall time was not measured again. If output stops
  before the next scan, a dead placement stays until more output, a resize or
  a clear (with an animated image it keeps the frame timer, as one whose cells
  were overwritten already does).
- [x] **RV-127** (S, code) — an animated image shown through placeholder cells
  keeps the frame timer while its virtual placement lives, also with no
  placeholder in view (`Store::next_frame_at`), against 0% idle CPU.
  Fixed 2026-12-24 (`fix/offscreen-animation`): the timer looks at the visible
  cells, which also ends the timer that the note on RV-63 mentions. Left: the
  time of that look was not measured.
- [x] **RV-64** (S, code) — `NS_NOT_FOUND` in
  `src/platform/macos/native/view.rs` is `usize::MAX`; AppKit's value is
  `NSIntegerMax`.
  Fixed 2026-12-24 (`fix/ime-input`). Left: not tried with a real input
  method.
- [x] **RV-65** (S, code) — the text being composed is not drawn while the
  program hides the cursor (`src/render/renderer/frame.rs`).
  Fixed 2026-12-24 (`fix/images-under-popups`). Left: not tried with a real
  input method; a cursor scrolled out of view still takes no composition.
- [x] **RV-66** (S, code) — inside a Hebrew or Arabic run the candidate window
  opens at the logical column, not the drawn one (`src/app/window.rs`).
  Fixed 2026-12-24 (`fix/ime-input`). Left: not tried with a real input
  method; a cursor scrolled out of view keeps its logical column.
- [x] **RV-67** (S, code) — a history deletion leaves a temp copy of the file
  behind if reading its metadata fails just before the rename
  (`remove_command_from_file_using`, `src/terminal/history.rs`).
  Merged 2026-12-23 (#224). Copies left by older versions stay.
- [x] **RV-68** (S, code) — an existing `$HISTFILE` is edited whatever shell
  runs in the pane, so an inherited one can belong to another shell. This is
  the one way left around D4.
  Merged 2026-12-23 (#226): it is edited only when the running shell uses the
  variable and the name does not point to another shell. The rest is RV-92.

Found while fixing RV-15, RV-21, RV-27 and RV-30:

- [x] **RV-70** (S, run) — find patterns have no length limit and compile on
  the main thread at every refresh: a 1 MiB character class with `{256}`
  freezes the app for 15 s (`src/terminal/regex_lite/`).
  Merged 2026-12-23 (#213): too large repeated classes are refused. What is
  left is RV-82 and RV-83.
- [x] **RV-71** (S, run) — eight nested `){256}` closed by `){0}` overflow a
  multiplication in the find prefilter and panic in debug builds
  (`src/terminal/regex_lite/prefilter.rs:280`). Release builds are right.
  Fixed: the prefilter widths saturate, and a `{0}` still brings them to 0.
  Nothing left.
- [x] **RV-72** (S, run) — many REPs with huge counts add up: 64 KiB of
  `a CSI 65535 b` takes 1.28 s on a 400x100 grid. Write repeats per row
  segment, as printed ASCII runs do (`src/terminal/grid/mod.rs`).
  Fixed 2026-12-24 (`fix/rep-cost`). Release build, 64 KiB, 400x100: main
  screen 1.22 s to 0.08 s, scroll region 5.8 s to 0.09 s, insert mode 9.9 s to
  0.12 s, alternate screen region with an image 5.4 s to 0.09 s. Left: a REP
  still costs up to a screenful; RV-107, RV-108 and RV-112.
- [x] **RV-107** (Low, S, run) — `CSI 65535 I` and `CSI 65535 Z` (tab forward
  and back) loop once per count: 64 KiB of them take 0.15 to 0.20 s
  (`tab_forward`, `tab_backward`, `src/terminal/grid/mod.rs`). Capping the
  count at the columns gives the same result. Found while fixing RV-72.
  Fixed 2026-12-24 (`fix/tab-stop-cost`).
- [x] **RV-108** (Low, S, code) — REP of a character cluster can write another
  cluster: the scroll it causes may renumber the clusters while the old id is
  still in use (`repeat_previous`, `gc_clusters`). Found while fixing RV-72.
  Fixed 2026-12-24 (`fix/tab-stop-cost`).
- [x] **RV-112** (Low, S, run) — REP is still slow on made-up image streams:
  4,095 placements on the main screen and one tall one on the alternate screen
  take 2.4 s for 64 KiB (`scroll_rows_of_repeats`,
  `src/terminal/grid/mod.rs`). Move each placement by all steps in one pass
  over the store; the review tried it: 0.2 s. Also add a `C=1` image to the
  `MODES` of `repeat_tests.rs`, which misses a region of one row.
  Fixed 2026-12-24 (`fix/tab-stop-cost`). Left: a placement being clipped
  still takes one step per row, as clipping rounds at each.
- [x] **RV-116** (Low, S, run) — ordinary printing has the fault of RV-108 too: a
  wide pictograph typed at the shell prompt gets a cluster id, and if the wrap
  before it scrolls and the clusters are collected, the id is freed before its
  cell is written (`char_cell`, `src/terminal/grid/perform.rs`; `put_char`).
  The cell then shows nothing, or a later cluster. Hold the id as REP does.
  Also: no test sees that `scroll_alt_by_rows` clips row by row; an image two
  pixel rows tall over three rows (`v=2,r=3,C=1`) in `repeat_tests.rs` would.
  Fixed 2026-12-24 (`fix/print-cluster`); nothing left.
- [x] **RV-73** (S, code) — on Linux, Litty's own title band stays visible in
  full screen (`src/app/csd.rs`).
  Fixed 2026-12-24 (`fix/linux-small`): full screen hides the band, its window
  buttons and its hit area, and the grid takes the space. Not tried on a Linux
  desktop (X11 or Wayland).
- [x] **RV-74** (S, code) — holding the full screen key repeats the action, so
  the window flips until the key is released (`src/app/actions.rs`).
  Fixed 2026-12-24 (`fix/fullscreen-repeat`) for every action that opens,
  closes or toggles. Not tried with a real held key.
- [x] **RV-109** (S, Linux X11, code) — a key held while another window gets
  the focus counts as a new press there, so holding the new window key can
  open one window after another. Tell `HeldShortcut` about the held keys on
  focus-in, without marking their events as repeats
  (`src/platform/linux/native/x11.rs`). Found while fixing RV-74.
  Fixed 2026-12-24 (`fix/linux-small`): the keys down at focus-in are read from
  `KeymapNotify`, and the first press of one runs no once-per-press action.
  Not tried with a held key on an X server.
- [x] **RV-75** (S, run) — `scripts/linux/test.sh` stops at clippy on arm64
  Linux: `src/platform/linux/native/xim.rs:383` converts a `wchar_t` that is
  already `u32` there.
  Fixed 2026-12-24 (`fix/linux-small`): the preedit text is read as `u32`, so
  there is no conversion. Clippy on arm64 Linux was not run.
- [x] **RV-76** (unknown, run) — two render tests fail in that container on
  arm64 with software Vulkan: `rounded_corners_fade_a_premultiplied_frame`
  (it passes when run with few others) and
  `narrow_tabs_are_drawn_where_they_can_be_clicked`. CI on x86-64 passes; the
  cause was not investigated.
  Fixed 2026-12-24 (`fix/arm-render`): a fault in the tests, not in the
  renderer. They, and `precise_scroll_gpu_pixels` with them, drew with 16x16
  glyph atlases that were never written; Vulkan leaves those texels undefined,
  and lavapipe handed back freed memory, so the result depended on what had
  run before. The atlases are now zeroed (`backend::blank_texture`). CI had
  not run these tests on lavapipe: its full run is before the driver is
  installed. Left: nothing to add to CI; its lavapipe step (x86-64) runs
  all three since this change, after they had passed only on arm64.

Found while fixing RV-70:

- [x] **RV-82** (S, run) — a large class is slow on text that is not ASCII:
  16,384 members take 3.1 s on 1.4 MB (`src/terminal/regex_lite/`).
  Fixed: class ranges are sorted and merged at compile time and searched by
  bisection (5.5 s to 7 ms on 1.4 MB of `é`). Nothing left.
- [x] **RV-83** (S, run) — a pasted find pattern has no length limit: a 16 MiB
  line costs 118 ms at each refresh, and the compile time is not counted in
  the find pacing (`last_cost`).
  Fixed: patterns over 65,536 chars are refused, and compile time counts in
  the pacing. What is left is RV-111.
- [x] **RV-111** (Low, S, run) — a plain substring search is quadratic on made-up
  text: 65,536 times `a` on runs one char shorter takes 0.57 s on 1 MiB, and
  1.15 s case-insensitive, as an all-lowercase query is; 1,024 times `a` takes
  14 ms case-sensitive (`src/terminal/regex_lite/simd.rs`). Found while fixing
  RV-83, whose limit bounds it.
  Fixed 2026-12-24 (`fix/search-cost`): for needles over 32 bytes, once failed
  candidates outweigh the text read, Knuth-Morris-Pratt reads the rest. Release
  build, 65,536 times `a` on 1 MiB: 0.59 s and 1.13 s to 1.2 and 1.4 ms. Left:
  needles up to 32 bytes still verify every candidate (at most 32 bytes per
  text byte). Case-insensitive non-ASCII and regex patterns use the NFA, linear
  in text times instructions (at most 2,048), not text plus needle.

Found while fixing RV-67, RV-68 and RV-84:

- [x] **RV-90** (S, code) — a failed copy of the new binary, for example on a
  full disk, can leave `<exe>.new` behind until the next update: the clean-up
  guard is created after the copy (`src/update/install.rs:469`).
  Fixed 2026-12-24 (`fix/update-leftover`): a failed copy, signature or rename
  removes `<exe>.new`, and a failed download removes `<asset>.part`.
- [x] **RV-91** (S, run) — `cargo test` starts real shells with the `HOME` it was
  given, and each run adds three lines to the `.bash_history` there: on a
  developer's machine, the real one. Give these tests a `HOME` of their own.
  Fixed 2026-12-24 (`fix/test-home`). Two full runs with a fresh `HOME` left
  nothing in it. Not checked: the ignored tests, and runs on Linux.
- [x] **RV-92** (S, run) — what RV-68 leaves: in bash, `~/.zsh/cache/history` is
  still edited, since only the last directory is checked, and rbash, ksh93 and
  mksh no longer edit their own `$HISTFILE` (`is_own_histfile`,
  `src/terminal/history.rs`).
  Fixed 2026-12-24 (`fix/history-leftovers`): when the file and its directory
  name no shell, the nearest directory above, below `$HOME`, decides. rbash
  counts as bash. ksh93 and mksh stay refused: their files are binary, and
  removing a line could cut it out of a longer command. That happened with
  `/bin/ksh` on macOS, which is ksh93. A binary file is now never changed,
  whatever shell runs, and the alert says why. The file a symlink leads to is
  judged as well, also for the default files, and refused when it names only
  another shell, whatever the link is called. Left: a file whose path names no
  shell counts as the running shell's own. The unreadable `$HISTFILE` is RV-121.
- [x] **RV-93** (unknown, run) — with a read-only home directory, a few runs
  showed no error after a history deletion failed; the last 8 all did. The
  file never changed. The cause was not investigated.
  Investigated 2026-12-24 (`fix/history-leftovers`), still open: the runs could
  not be explained. Two ways to lose a report were found and fixed: the window
  closed before the result came, and a notice under the inspector counted as
  seen. Ruled out: 5,000 failed deletions in a read-only directory, with the
  popup open or closed, each gave the error; it is an alert, so no key or frame
  clears it; a later result does not replace it; the wake-up is sent after the
  result. Not a lost error, but it looks like one: deleting before the list has
  loaded does nothing, and an entry the shell could not save gives only the "Not
  found" notice.
  Fixed (`fix/history-quit-report`): quitting, also a Dock Quit or logout,
  waits up to 1 s for pending deletions and reports a failure, an unseen notice,
  or that a deletion had not finished. A notice counts as seen only when the
  inspector covers none of the text the popup shows. Left: SIGTERM, SIGHUP,
  SIGINT and a lost Wayland connection end the process without a report; an
  alert during logout waits for a click and may hold up the logout; no test
  covers the Linux call of `exiting`; no real dialog was seen at quit.
- [x] **RV-120** (High, S, run) — a reload that arrives in the open history popup
  changes what is selected: the selection was an index, so Shift+Delete,
  Ctrl+D, Enter or Tab acted on another entry (`HistorySearch::poll`,
  `src/app/history_ui.rs`). Opening the popup shows the old list and asks for
  the reload, so it happened when another shell had saved a command since.
  Fixed 2026-12-24 (`fix/history-select`): the selection follows the entry. After
  a reload, run, insert, delete and clicks on results wait until a frame has
  shown the new list; if the entry is gone, the one in its place is selected.
  Deleting at the end of a scrolled list could also leave the selection above
  the rows drawn. A double click across a reload runs only the command its first
  click selected. Left: making the window lower does not scroll to the selection.
  After a reload, a frame counts as having shown the list also when the inspector
  covers the selected row in a short window.
- [x] **RV-121** (Low, S, run) — a default history file that links to another
  shell's gave "Another history file still has deleted commands", and "Not found"
  when it could not be read; so did an unreadable `$HISTFILE` under ksh93 or
  mksh (`active_shell_history_files`, `src/terminal/history.rs`).
  Fixed 2026-12-24 (`fix/history-select`): the link has its own notice, and what
  cannot be read is an error. Such files are still never edited. Left: a custom
  `$HISTFILE` that links to another shell's keeps the general notice.
- [x] **RV-122** (Low, S, run) — a deletion removed the blanks around `$HISTFILE`,
  reading did not. bash, zsh and ksh93 keep them, so the deletion could edit a
  file the shell does not use (`active_shell_history_files`).
  Fixed 2026-12-24 (`fix/history-select`): the name is used as it is.

Found while doing group 13:

- [x] **RV-95** (S–M, run) — listing all matches of a pattern such as
  `\w*[@#]|a` is quadratic: 9 s for one line of 64,000 characters, on the main
  thread (`src/terminal/regex_lite/mod.rs:162`, `src/terminal/search.rs:358`).
  Merged 2026-12-23 (#234): 6 s became 3 ms. Texts past a 16 MiB budget (about
  19 MB for this pattern) are still quadratic.
- [x] **RV-96** (unknown, macOS, run) — about 215 MB of GPU memory sometimes
  stays after many images are deleted and the screen is reset. Some runs give
  it back within 20 s. The cause was not investigated.
  Investigated 2026-12-24 (offscreen renderer, 6,000 sixels of 600x360, then
  delete all and reset): what stays is the Rust heap, not GPU memory. mimalloc
  tags its mappings 100, which `vmmap` and `footprint` report as
  "IOAccelerator"; with `MIMALLOC_OS_TAG=240` those rows fall from 130 MB to
  64 KB. Real GPU memory goes back with the textures (Metal 14 MB,
  "IOAccelerator (graphics)" 1.3 MB). After 20 s idle the footprint was
  150-176 MB; neither more frames nor more time lowered it. `mi_collect(true)`
  brought it to 55-73 MB in four runs, but only from 159 to 148 MB in another.
  With `MIMALLOC_PURGE_DELAY=0` it was 28-32 MB (two runs). Likely cause, not
  read in mimalloc's code: freed pages are purged after a delay, by a later
  allocator call, which an idle process does not make. Proposed: call
  `platform::release_free_memory` once, on a deadline a few seconds after
  images are dropped (about 40 lines), or set the purge delay to 0 (a few
  lines; its cost on the output and frame benchmarks must be measured first).
  Fixed 2026-12-24 (`fix/image-release`): 3 s after the last image was
  dropped, once 16 MiB have been, the app calls `release_free_memory` once
  (`src/app/image_release.rs`). The likely cause above is confirmed in
  mimalloc 3 (`src/arena.c`): freed pages are purged 1 s later, and only from
  an allocator call. Offscreen renderer, 6,000 sixels of 600x360: footprint
  164-183 MB idle before the call, 29-103 MB after it, which takes 0.45-1.4 ms.
  Left: in part of the runs about 45 MB stay in mimalloc (at 3 s, 5 of 12
  ended at 92 MB, 7 at 47 MB); a second call, or `mi_collect` on the decoding
  thread, does not free them, and with `MIMALLOC_PURGE_DELAY=0` none of 10 runs
  kept them. Guess, not verified: `MADV_FREE_REUSABLE` fails on the larger
  ranges of a delayed purge, and mimalloc falls back to `MADV_DONTNEED`, which
  does not lower the footprint. The running app and Linux (`malloc_trim`) were
  not measured.
- [x] **RV-97** (S, run) — shrinking the window while the history popup or the
  config box is open leaves stray pixels at its edge until the next resize.
  Seen on Linux X11 only; macOS was not tried.
  Fixed 2026-12-24 (`fix/popup-redraw`): stale box cells in the unused extra
  rows were drawn below the grid; reproduced and fixed offscreen on macOS. Not
  seen in a running app, and not re-checked on X11.
- [x] **RV-98** (S, run) — checking for updates while an install runs replaces
  the install's progress window and then closes it; the install goes on
  (`src/app/actions.rs:77`, `src/app/user_event.rs:129`). Seen on Linux; macOS
  shares the code.
  Fixed 2026-12-24 (`fix/update-progress`). Not yet seen in a running app on
  either platform.
- [x] **RV-99** (S, Linux, run) — without a UTF-8 locale `zenity` refuses text
  with `…`, so a dialog that contains one cannot open. The progress window
  already sends `...`.
  Fixed 2026-12-24 (`fix/zenity-ellipsis`): without a UTF-8 locale every zenity
  argument is made ASCII (`…` as `...`, any other such character as `?`). Not
  run against a real zenity. Left: the `notify-send` fallback gets the text as
  it is.
- [x] **RV-124** (S, Linux, code) — without `zenity`, all history errors share
  one title, and only the first notification of a title is shown, so a later,
  different error is silent.
  Fixed 2026-12-24 (`fix/zenity-ellipsis`): an alert is notified once per title
  and message, for every alert, among the last 32. Not seen in a running app.
- [x] **RV-100** (S, code) — a Kitty image with `z >= 0` is drawn over the
  popups and boxes of the app (`submit`, `src/render/renderer/frame.rs`).
  Fixed 2026-12-24 (`fix/images-under-popups`). Left: images still hide the
  scrollbar, progress bar, split dividers and bell outline, and the `yo`
  answer, which is terminal text; not drawn on Linux.
  Follow-up (`fix/popup-redraw`): over a pane scrolled by part of a row the
  image was cut half a row off boxes and labels, which do not scroll.
- [x] **RV-101** (S, run) — the config box shows a decomposed accent (`e` and
  U+0301) in two cells (`src/render/renderer/ui/config_notice.rs`).
  Fixed 2026-12-24 (`fix/popup-redraw`) in every overlay and the tab titles,
  which now also give wide characters two columns. Left: the app's own text
  does not join emoji sequences (ZWJ, VS16, flags, skin tones) or reorder
  right-to-left text.
- [x] **RV-102** (S, code) — the comment on `shell-integration` in the config
  template leaves out fish, nushell and elvish (`TEMPLATE`, `src/config.rs`).
  Fixed 2026-12-24 (`fix/update-leftover`): the comment names all of them.
- [x] **RV-103** (S-M, run) — the 16 MiB budget of #234 bounds only the visited
  bitset, not the job stack
  (`src/terminal/regex_lite/backtrack.rs:107,154,196`): Find with `[^"]*` on
  output without a `"` peaks at 24 MiB on 0.83 MB of text (12 MiB before) and
  at 389 MiB on 12 MB (`scrollback-limit` = 100 MB; 12 MiB before). The memory
  is freed when the search ends. Found by the independent review of #234, which
  found no release blocker.
  Fixed 2026-12-24 (`fix/find-memory`): the peak heap for `[^"]*` went from 24
  to 0.4 MiB (0.83 MB of text) and from 390 to 5.7 MiB (12 MB); the job stack
  stops at 12 MiB (18 while it grows). Left: a loop over more than one char
  whose exit may go on (`(?:ab)*a[@#]|a`) falls back to the PikeVM past 2^19
  jobs. Listing all its matches on 6 to 12 MB then takes 1.4 to 2.6 times as
  long as before, with up to 34 MiB of heap. A loop with a fixed step of
  several chars over unbroken runs of 100,000 chars or more can overflow many
  times and read the same tail each time (5 MB of made-up text: 0.33 to 2.1 s).
  No pattern on ordinary text did that in the review.
- [x] **RV-106** (S, code) — images in an unfocused split are not faded like
  its cells: the cell shader fades by `unfocused_dim`
  (`src/render/shaders/shader.metal:695`), the image shaders only sample
  (`src/render/shaders/shader.metal:757`,
  `src/render/shaders/image.wgsl:37`). Found while fixing RV-100.
  Fixed 2026-12-24 (`fix/image-dim`). Left: not drawn on Linux (Vulkan).
- [x] **RV-113** (S, run) — `row - ctx.bands` in `Renderer::cover`
  (`src/render/renderer/frame.rs`) underflows when the history popup starts at
  row 1 under two bands with an image visible: debug builds panic, release
  builds probably cut at the wrong place. Two bands exist only with the Linux
  title bar (`src/app/window.rs:74`, `:86`). Checked by reading only: Linux
  places images too. Placement in `collect_pane_instances` has no platform
  gate, and the Vulkan backend draws them (`draw_image_quad` in
  `src/render/backend/linux_gpu/pass.rs`, `src/render/shaders/image.wgsl`).
  Fixed 2026-12-24 (`fix/two-band-cover`). Not run on Linux. What is left is
  RV-115.
- [x] **RV-114** (S, code) — glyphs evicted from a full atlas while the
  overlays are drawn are repaired only in the next frame, and nothing asks for
  one (`take_evicted`, `src/render/renderer/frame.rs:211-219`), so rows that
  did not change could show wrong glyphs until then. Not reproduced.
  Fixed 2026-12-24 (`fix/atlas-popup`): reproduced with the find box; the rows
  are rebuilt and the overlays redrawn in the same frame, at most twice.
  Content that never fits keeps wrong glyphs and asks for no frame. Run on
  macOS only.
- [x] **RV-115** (Low, S, code) — the history popup is sized by the window's
  rows, not the grid's (`history_popup_geometry`,
  `src/render/renderer/mod.rs`): in a short window with the Linux title bar and
  the tab strip it runs one row past the grid, and its top row is drawn over
  the strip without the popup's background. Found while fixing RV-113.
  Fixed 2026-12-24 (`fix/atlas-popup`): the popup is sized by the grid's rows
  and starts below the bands. It needs 7 grid rows, bands included (before: 7
  window rows), so a window that short under one or two bands shows none. Not run on Linux; mouse clicks in the popup not
  tried in the app.

Found in the fixes and reviews of 2026-12-24:

- [x] **RV-128** (Low, S, code) — history popup, what RV-120 leaves: a frame
  counts as having shown a reloaded list also when the inspector covers the
  selected row (`src/app/window.rs`), and making the window lower does not
  scroll to the selection (only a reload and the keys do,
  `src/app/history_ui.rs`).
  Fixed 2026-12-24 (`fix/history-small`): run, insert and delete wait until a
  frame has shown all of the selected command that fits its row, and every frame
  scrolls to the selection. Left: in a short window the inspector can cover every
  row, so Enter does nothing after a reload until the inspector is closed or the
  window is larger. Without a reload, a selection moved under the inspector still
  runs.
- [x] **RV-129** (Low, S, code) — after a double click in the history popup has
  run a command, a third click within 450 ms counts as a double or triple click
  in the pane, when it is on the row of the last click there. Set
  `last_click_time` to `None` when `click` returns a command
  (`src/app/window_event.rs`).
  Fixed 2026-12-24 (`fix/history-small`), as described.
- [x] **RV-136** (Low, S, run) — the Ubuntu CI job installs Mesa from the apt
  mirror inside its 8 minute limit (`.github/workflows/ci.yml`), so a slow
  mirror cancels the job; it happened on #279.
  Fixed 2026-12-24 (`fix/misc-small`): the download gets three attempts of 120 s
  before the unlimited install, and the Ubuntu job 12 minutes. Not run in CI
  yet. Left: `apt-get update` and the `xdg-utils` install have no such limit.
- [x] **RV-137** (Low, S, code) — OSC 7 refuses a path with 14 or more `;`
  (16 parameters or more, `src/terminal/grid/perform.rs`). The reason is gone
  since RV-118: the grid now gets all parts. Litty's own scripts encode `;`.
  Fixed 2026-12-24 (`fix/grid-small`). The limit is gone; a report over the
  OSC size limit (`MAX_OSC_BYTES`) is still dropped whole. Nothing left.
- [x] **RV-138** (Low, S-M, code) — a program that dies inside an OSC: the 5 s
  timeout is noticed only at every 1024th byte (`feed_byte`,
  `src/terminal/grid/mod.rs`), so a prompt without escapes stays hidden until
  then, and Cmd+K does not help (`clear_screen_and_history`, `viewport.rs`,
  ends only a string already being discarded). A clear could also end an OSC
  that is older than 5 s.
  Fixed 2026-12-24 (`fix/grid-small`). Clearing the screen now ends an OSC
  older than 5 s, whether or not the timeout has been seen. Without a clear
  nothing changes: no check per read was added, as it could only start the
  discard, which hides the prompt just the same and would drop a short, slow
  OSC that is obeyed today. Left: a clear in the first 5 s does nothing to
  the OSC; an APC older than 5 s whose timeout has not been seen still takes
  two clears; a slow program's OSC older than 5 s is dropped by a clear, and
  what is left of it is printed.
- [x] **RV-139** (Low, S, code) — Linux: without a UTF-8 locale the
  `notify-send` fallback gets non-ASCII text as it is (`show_notification`,
  `src/platform/process.rs`; only the `zenity` arguments are made ASCII). Left
  by RV-99.
  Closed 2026-12-24, not a fault, no code change.
  `notify-send` 0.8.6 under `LC_ALL=C`, `POSIX`, a missing locale or no locale
  variable exits 0, and a stub notification service on a private bus got `…`,
  `ệ` and `“”` unchanged, so converting the text would only lose it. In the
  same image `zenity` refuses `…` under `LC_ALL=C`. Not tried: other libnotify
  versions, a real notification daemon.
- [x] **RV-140** (Low, S, code) — the animation timer and the drawing do not
  look at the same rows. A normal placement visible only in the extra row of a
  partial scroll does not advance: `next_image_frame` looks at `rows`,
  `visible_images` at one more (`src/terminal/grid/images.rs`). The other way
  round, a placeholder cell in the empty margin of its box keeps the timer
  while in view.
  Fixed 2026-12-24 (`fix/grid-small`): the timer counts the extra row too.
  Left: the placeholder in the margin still keeps the timer. Telling that it
  draws nothing needs its image row and column, which follow from the cells
  to its left (`placeholder_images`), so the timer, asked on every event loop
  pass, would have to walk those runs as the drawing does.
- [x] **RV-142** (Low, S, run) — text of the AI bridge goes through a vte parser
  of its own (`ai_display`, `src/app/ai_bridge.rs`), but `Grid` keeps string
  state for the PTY's parser. With a read of the PTY cut inside a sequence, a
  held-back `ESC` or an APC was lost, an OSC lost its size limit, timeout and
  discard, and the rest of a CSI or DCS was printed.
  Fixed 2026-12-24 (`fix/second-parser`): `Grid::feed_local` sets that state
  aside while it shows such text and puts it back after; the scroll FPS
  benchmark uses it too. Left: cursor, pen and modes are still shared, so a
  colour the PTY has set is reset by the AI text, and new parser state in
  `Grid` has to be added to `feed_local` by hand.
- [x] **RV-145** (Low, unknown, run) — three tests failed on arm64 Linux in one
  run of all tests in parallel with `--include-ignored`, and passed with
  `--test-threads=1`: `incremental_search_text_matches_a_fresh_snapshot`,
  `shrinking_rows_with_full_scrollback_keeps_history_within_its_limit`
  (`src/terminal/grid/tests.rs`) and
  `find_on_a_snapshot_with_a_dead_prefix_matches_a_fresh_build`
  (`src/terminal/search.rs`). Found while fixing RV-76.
  Fixed 2026-12-24 (#318): two ignored benchmarks changed the process-wide
  scrollback limit under the other tests. The limit is per thread in test
  builds; the product is unchanged. On macOS only the last two failed before the
  fix; that the first has the same cause is inferred, and arm64 Linux was not run
  again. Left: other process-wide settings that tests can change, such as the
  colour scheme and the running shell; no failure was seen from them.
- [x] **RV-146** (Low, unknown, run) — `fish_removes_its_data_dir_entry`
  (`tests/yo_shells.rs`) fails in the arm64 Linux container. Found while fixing
  RV-76.
  Fixed 2026-12-24 (#319), a fault in the test only: fish's `grep` function
  colours the match, and the codes split the bytes the test looks for. Checked on
  arm64 Linux with fish 4.0.2.
- [x] **RV-147** (Low, S, run) — in `tests/yo_shells.rs`, `run()` checks that the
  output does not hold `command not found`. That check cannot fail for fish, which
  says `Unknown command` (seen with 4.0.2). Found while fixing RV-146.
  Fixed (#320): the check looks for the words of every shell the tests run.
- [x] **RV-148** (Medium, S-M, run) — nushell's prompt repaint erased the end of
  an AI answer: Litty left no room for the prompt rows nushell takes back. Fixed
  (#324): nushell repaints on SIGWINCH and the answer is padded by those rows,
  counted again after a resize. Left: narrowing the pane while the AI works
  erases the typed `yo` line (0.110.0, 0.118.0) or leaves part of a wrapped
  prompt above the answer; 0.101.0 leaves a blank row below it.
- [x] **RV-149** (Low, S, run) — where the shell clears the typed `yo` line
  itself, the test did not check that the line was not run as well. Fixed (#324):
  it runs one more command and looks at everything printed up to its end.
- [x] **RV-150** (Medium, S-M, run) — three gaps the reviews of RV-148 left. The
  wait for the prompt after an answer had no bound, so without that prompt the
  pane only queued keys and Ctrl+C did not end it. The answer held after a resize
  had none either. A quoted or continued request was padded by 8 rows at most.
  Fixed 2026-12-25 (`fix/ai-prompt-wait`): both waits end after 2 s or on
  Ctrl+C, and the padding takes all rows. Ctrl+C also ends the wait for the
  first prompt (no time bound there). When the redraw does not come, the queued
  input is dropped with a notice, and a suggestion run afterwards is still
  recorded. The repaint chord and the `yo` hook are bound in the vi keymaps of
  zsh, Bash and fish too, and macOS Bash 3.2 no longer errors on the chord.
  The chord leaves vi command mode, so a suggestion is typed as text. A keymap
  the user deleted is skipped without an error.
- [x] **RV-152** (High, S, run) — on the direct path (nushell, Bash 3.2, a `yo`
  line that starts with a space or exceeds 4096 bytes) Litty cleared the line
  with `Ctrl+E Ctrl+U` and sent Enter. Where the keys do not clear it (vi
  command mode; also vi insert mode with the cursor inside the line, and nushell
  vi insert mode anywhere) the shell ran the query as a command. Fixed 2026-12-25
  (`fix/ai-prompt-wait`): Litty sends Ctrl+C, or a private chord in fish, and
  never Enter. The status the shell reports for the dropped line is ignored.
  With a pending key in vi command mode or a history search no new prompt may
  open; the request waits, and Ctrl+C ends it and sends the key again. An Enter
  with Shift or Ctrl held that reaches the shell as a return is intercepted too,
  and a `yo` line from the history search that Litty would intercept is not run.
  Left: a shell that traps and ignores INT keeps the line, and the next Enter
  runs it. With `r` pending, nushell 0.118.0 takes the Ctrl+C as the replacement
  character and redraws the prompt with the line still in it: the request does
  not wait, and the next Enter can run the line. Returns that are still not
  intercepted: Ctrl+M, Ctrl+J, a `text:` binding with `\r`, and an unbracketed
  paste that ends in a newline.
- [x] **RV-153** (Medium, S, run) — a second `yo ...` line typed with Enter
  while the AI works is queued as input and was written to the shell as it was.
  No request started, and Bash 3.2 and nushell parsed the line as shell syntax:
  of `yo why; touch Q` they ran `touch Q`, as did Bash 5 with a newline for the
  Enter. Fixed 2026-12-25 (`fix/ai-prompt-wait`): such a line is put on the
  prompt without its Enter and what follows it is discarded with a notice, so
  that the user's Enter is intercepted. Where Litty drops `yo` lines itself, a
  queued line that cannot be read from its bytes (editing keys, a paste) loses
  its Enter too. Behind a suggestion a queued `yo` line is discarded whole.
  Left: Ctrl+O (Bash `operate-and-get-next`) enters a line and is not counted
  as an Enter; in zsh, Bash 5 and fish a queued `yo` line entered with
  a carriage return is not run, but its question is still lost without a
  notice. On those shells an unreadable line is written as before, so a pasted
  line that starts with a space runs as a command. Ctrl+J or Ctrl+M encoded as
  a letter (Kitty, modifyOtherKeys) is not counted as an Enter.
- [x] **RV-154** (High, S-M, run) — in nushell 0.101.0 and 0.110.0 with a
  prompt indicator such as `> `, Litty read the indicator as a part of the
  line, so no typed `yo` Enter was intercepted and nushell ran the line. Those
  versions print `OSC 133;B` in front of the indicator; 0.118.0 prints it
  behind. Fixed 2026-12-25 (`fix/nu-prompt-indicator`): below 0.118 the
  integration reports the indicators before each prompt (`778;indicator`), and
  the input starts behind the one on screen. Left: nushell 0.111 to 0.117 were
  not tried. An indicator is not found if its closure shows another text at
  each call, if it holds a newline, or if the prompt in front of it ends with
  the same text. Below 0.118 a line taller than the screen is painted without
  marks and is not intercepted. The right prompt is RV-155.
- [ ] **RV-155** (Medium, S-M, run) — in nushell (0.101.0 and 0.118.0) a right
  prompt on the input row is read as the end of the line: with `RIGHT` there,
  the query of `yo why; touch RAN` was `why; touch RANRIGHT`. The line is still
  intercepted and nothing runs, but the AI gets that text; by default nushell
  shows date and time there. 0.118.0 marks its right prompt with `133;P;k=r`,
  the older ones print it between `ESC 7` and `ESC 8`. Found while fixing RV-154.

## 13. Improvements

Not defects: changes that stop the same kinds of problem from coming back, or
that help users notice them. RV-50 and RV-51 first; they fit well next to
group 4.

- [x] **RV-50** (S) — test the docs against the code: every key, accepted value
  and default in `docs/guide/configuration.md`, and its example file, must
  pass through the config parser. No test reads the docs today; this one would
  have caught RV-12 and RV-13.
  Merged 2026-12-23 (#232). Numeric ranges are not compared: the parser
  clamps them. Docs-only pull requests now run the tests.
- [x] **RV-51** (S–M) — show config errors in the app. `Config::load`
  (`src/config.rs:273`) reports them on stderr only, so a user who starts
  Litty from the Dock never learns that a line was skipped.
  Merged 2026-12-23 (#230): a box in the window, at start and after a reload,
  once per set of problems.
- [x] **RV-52** (M) — fuzz the image, VT and regex parsers, and add tests that
  bound their cost. Today there are a few seeded random tests and some limits
  (regex scan time, placement count), but none for the cost of an image
  command or for nesting depth: the class of RV-03, RV-05 and RV-30.
  Merged 2026-12-23 (#229). The random tests found a crash, fixed there: a `#`
  color with a non-ASCII digit (OSC 4, 10, 11, 12) aborted the app. What they
  leave open is RV-95.
- [x] **RV-53** (S–M, Linux) — show update progress. `show_progress_dialog` is
  empty in `src/platform/linux/dialog.rs:3`, so checking for and installing an
  update gives no sign of progress.
  Merged 2026-12-23 (#228): a `zenity` window, or a notification without it.
- [x] **RV-54** (S) — `README.md:30` promises full Unicode support, while
  ISSUE-033 records that Devanagari and some combining marks are not shaped.
  State the limit, or link the issue.
  Merged 2026-12-23 (#231). On macOS the signs and marks of ISSUE-033 are drawn;
  only consonants do not join across cells.

## Ideas, not scheduled

Not defects: missing `command`, `env` and config-include keys; remote control;
an option to open new windows in full screen; iTerm2 images (OSC 1337) and
Kitty notifications (OSC 99); XTVERSION, the title stack (`CSI 22/23 t`),
DECSTR, DECKPAM and mode 2048.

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
| 2026-12-23 | Merged RV-12, -17, -04, -05, -03 and -20 (#201 to #206), each with an independent review except RV-12 | `cargo test` on macOS with all six: 1,162 passed, 0 failed, 20 ignored; CI passed on macOS and Linux |
| 2026-12-23 | Added RV-60 to RV-68, found during those fixes | Not started |
| 2026-12-23 | Merged RV-15, -21, -30 and -27 (#208 to #211), each with an independent review | `cargo test` on macOS with all four: 1,185 passed, 0 failed, 20 ignored; CI passed on macOS and Linux |
| 2026-12-23 | Added RV-69 to RV-76, found during those fixes | Not started |
| 2026-12-23 | Merged RV-70, -69 and -77 (#213 to #215), each with an independent review and a QA run | `cargo test` on macOS with all three: 1,189 passed, 0 failed, 20 ignored; CI passed on Linux for all, on macOS for #213 and #215 (no runner for #214) |
| 2026-12-23 | Added RV-78 to RV-83, found during those fixes; RV-78, -79 and -81 re-run on `main` | Not started |
| 2026-12-23 | Removed group 12 (RV-44 to RV-49): review and measurement tasks | The list holds only defects and improvements |
| 2026-12-23 | Made the Linux smoke tests stable in CI: Xvfb no longer resets between clients (#218) | 0 of 600 runs failed, 5 of 640 before |
| 2026-12-23 | Merged RV-78, -80 and -79 (#219 to #222), each with an independent review | `cargo test` on macOS with all of them: 1,228 passed, 0 failed, 20 ignored; CI passed on Linux (no macOS runner); QA against a local stub server: passed, except one contrived form that is now in RV-88 |
| 2026-12-23 | Added RV-84 to RV-88, found during those fixes | Not started |
| 2026-12-23 | Merged RV-67, -84 and -68 (#224 to #226), each with an independent review and a QA run in the app | `cargo test` on macOS with all three: 1,221 passed, 0 failed, 20 ignored; CI passed on Linux for all, on macOS for #226 (no runner in time for the others) |
| 2026-12-23 | Added RV-89 to RV-93, found during those fixes; widened RV-81, narrowed RV-86 | Not started |
| 2026-12-23 | Merged RV-50 to RV-54 with RV-13 (#228 to #232), each with a QA run and, except the docs-only RV-54, an independent review | `cargo test` on macOS with all of them: 1,255 passed, 0 failed, 21 ignored; CI passed on Linux for the four with code, on macOS for #229 only (no runner for #228, #230 and #232) |
| 2026-12-23 | Added RV-94 to RV-102, found during those changes | Not started |
| 2026-12-23 | Merged RV-94 (#233) with an independent review; QA in the app covered the errors, not the look | `cargo test` on macOS: 1,258 passed, 0 failed, 21 ignored; CI passed on Linux (no macOS runner) |
| 2026-12-23 | Merged RV-95 (#234) with a QA run, without an independent review; dropped RV-89 | `cargo test` on macOS: 1,263 passed, 0 failed, 21 ignored; CI passed on Linux (macOS still pending) |
| 2026-12-23 | Independent review of #234; added RV-103 | 6.3M random pattern/text cases, old against new: 0 differences; no release blocker |
| 2026-12-23 | Merged RV-18 (#236) | Linux binary 5,069,440 to 4,736,080 bytes, measured locally, not on a CI build; `cargo test` on macOS: 1,263 passed, 0 failed, 21 ignored |
| 2026-12-23 | Merged #237 (benchmark repeatability) and #238 (links across rows); no item of this list | Test results not recorded here |
| 2026-12-24 | Merged, in #239 to #262: RV-09, -10, -11, -14 (#241), -29 (#243), -81, -85, -86, -88 (#242), -26 (#244), -98 (#245), -22 (#246), -103 (#247), -32, -33 (#248), -34, -35 (#249), -65, -100 (#250), -91 (#251), -74 (#252), -90, -102 (#253), -39 (#254), -72 (#255), -71, -82, -83 (#256), -97, -101 (#258), -107, -108, -112 (#259), -113 (#260), -60, -62 (#261), -59, -64, -66 (#262) | CI passed on Linux for all with code; independent reviews of #242, #247, #254, #255, #256, #258 and #259, most without one |
| 2026-12-24 | Merged, in #263 to #282: RV-110 (#263), -106 (#264), -116 (#265), -41 (#266), -43 (#267), -37 (#268), -111 (#270), -06 (#271), -114 (#272), -31 (#273), -61 (#274), -117 (#275), -115 (#276), -118 (#277), -92 (#278), -119 (#280), -28 (#281), -96 (#282); RV-93 investigated (#279), still open | CI passed on Linux for all with code; macOS runner not waited for in the later ones; independent reviews of #263, #273, #278, #279 and #280, most without one |
| 2026-12-24 | Merged, in #283 to #300: RV-120 (#283), -123 (#284), -121, -122 (#286), -99 (#287), -124 (#288), -104 (#289), -87 (#290), -58 (#291), -57 (#292), -105 (#293), -63 (#294), -19 (#295), -36 (#296), -127 (#297), -73 (#298), -75 (#299), -109 (#300) | `cargo test` on macOS for the last commit (on the branch of #300): 1,513 passed, 0 failed, 23 ignored; CI passed on Linux for all with code; macOS runner not waited for; independent reviews of #283, #286, #289 and #290, most without one |
| 2026-12-24 | Added RV-128 to RV-141, found during those fixes; RV-55 and RV-56 closed, not a fault | Not started |
| 2026-12-24 | Merged, in #302 to #315: RV-137 (#302), -138 (#303), -140 (#304), -128 (#305), -129 (#306), -130 (#307), -131 (#308), -135 (#309), -136 (#310), -125 (#311), -126 (#312), -142 (#313), -08 (#314), -16 (#315); RV-141 on `fix/heading-secret`; added RV-142 to RV-144 | `cargo test` on macOS for #313 to #315 together: 1,544 passed, 0 failed, 24 ignored; CI passed on Linux for those three; no independent review of them |
| 2026-12-24 | Merged RV-141 (#316), RV-76 (#317), RV-145 (#318) and RV-146 (#319); RV-144 on `fix/backtick-names`; RV-139 closed, not a fault; added RV-145 to RV-147 | `cargo test` on macOS for #318: 1,547 passed, 0 failed, 24 ignored; CI passed on Linux for all four; two independent reviews of #316, none of #318 and #319 |
| 2026-12-25 | Merged RV-147 (#320), RV-144 (#322), RV-148, -149 (#324), RV-38, -151 (#325), RV-42 (#326), RV-143 (#327), RV-150, -152, -153 (#330) and RV-132, -133 (#329); RV-134 closed, not reachable; RV-40 closed as a trade-off; added RV-154, fixed the same day, and RV-155 | `cargo test` on macOS and independent reviews for #329 and #330; Linux compiled and linted, the macOS CI job got no runner |
