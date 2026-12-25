# Project review — second backlog (2026-12-25)

Tracks what the second whole-project review found: what still leaks after the
fixes of the [first backlog](./2026-12-22-project-review-backlog.md), and what
else is wrong. The review ran on `75aa151`; findings were checked again on
`352ee1a`, and `src/` is the same at `ad9fc83`.

Seven reviewers covered the terminal core, the app and macOS layer, architecture
and rendering, features, performance, resource leaks and data leaks. Two further
passes tried to refute their findings and looked for what they missed: nothing
was refuted, several severities went down.

**Next up:** group 1, proposed for the hotfix after 0.16.1.
**State:** noted on 2026-12-25 for that hotfix; nothing is started.

Numbers continue from the first backlog, and its rules, effort sizes, severities
and evidence labels apply here. RV-89 and RV-155 stay there: the maintainer
dropped the first and skipped the second. Every item is older than 0.16.0 unless
it says otherwise.

## Progress

| # | Group | Worst | Effort | Items | Done |
| --- | --- | --- | --- | --- | --- |
| 1 | Next hotfix: AI, data leaks, history, memory | High | S–M | 12 | 0 |
| 2 | Medium, after that | Medium | S–M | 12 | 0 |
| 3 | Low priority | Low | S–M | 39 | 0 |
| 4 | Improvements | — | M | 2 | 0 |

## 1. Next hotfix

### AI on current models

RV-156 to RV-159 belong in one release: with only the default model changed, the
next question after a `cd` fails instead.

- [ ] **RV-156** (High, S, code + vendor pages) — two default models no longer
  exist, so `yo` fails with a 404 unless `ai-model` is set:
  `claude-sonnet-4-5-20250929` (retired 2026-11-30, `src/ai/config.rs:115`) and
  `kimi-k2.5` (retired in August 2026, `:131`). `deepseek-chat` (`:126`) was
  announced as discontinued on 2026-07-24. The vendor names `claude-sonnet-5-6`
  as the replacement. The OpenRouter, Qwen and Ollama defaults were not checked.
  Fix: new defaults, and a step in the release guide that checks them.
- [ ] **RV-157** (High on current Claude models, S, run with a stub server +
  vendor pages) — a `cd` between two questions breaks the session. The directory
  is part of the system prompt (`src/ai/prompt.rs:2`), and earlier thinking
  blocks are sent back (`src/ai/provider.rs:334`). Opus 5.6, Sonnet 5.6 and
  Fable 5.2 bind such a block to the exact system prompt and answer 400 when it
  changed; the 5.5 models may. Every later question fails too, until `yo reset`.
  Fix: keep the system prompt fixed for a session and send the directory with the
  question, as the exit status already is. The vendor allows leaving out all
  thinking blocks outside an open tool call, which could rescue a broken session.
- [ ] **RV-158** (Medium, S, code + vendor page) — with `ai-thinking` on, the
  request holds `enabled` and `budget_tokens` (`src/ai/provider.rs:154`), which
  Claude 4.7 and later refuse with a 400. Fix: send the form the vendor documents
  for the model.
- [ ] **RV-159** (Low–Medium, S, run with a stub server + vendor page) —
  compaction asks for `thinking: disabled` (`src/ai/mod.rs:612`), which Opus and
  Sonnet 5.5 and 5.6 and Fable 5.x refuse. The error is dropped (`:642`), so each
  question past the threshold first sends a request that fails, and the history
  keeps growing up to the 1M-token window. Fix: leave the field out for those
  models, and drop thinking blocks from the kept part, or RV-157 returns.

### Data leaks

- [ ] **RV-160** (Medium, S–M, run) — columns separated by tabs or cursor jumps
  reach the AI glued together: empty cells are dropped in
  `src/terminal/grid/prompt.rs:121`, `:151` and `:195`. The rules for AWS keys,
  GitHub tokens and `Bearer` need a word boundary, so they miss and the secret is
  sent. The AI also misreads ordinary `ls` output (`DesktopDocuments`). Fix:
  write such cells as blanks and trim the row's end.
- [ ] **RV-161** (Medium, M, run) — common secrets have no rule in
  `src/ai/redact.rs` and are sent: `scheme://user:pass@host`,
  `Authorization: Basic`, `Cookie` and `Set-Cookie`, `sk-`, `sk_live_`, `xoxb-`,
  `glpat-`, `npm_`, `pypi-`, `AIza`, `hvs.`, JWT, names such as `DB_PASS`,
  `PASSPHRASE` and `*_KEY`, Kubernetes `name:`/`value:` pairs, `.netrc`,
  `.pgpass` and `mysql -pX`. The guide says that the filter has gaps, but names
  none of these. Fix: add rules, ideally after RV-219; leave ordinary code alone.
- [ ] **RV-162** (Medium, M, run on the grid, not in the app) — a security fault
  in how the AI assistant decides what the user asked. This file is public, so
  the details stay out of it until a fix is released; the maintainer has them.
  The same fix covers a smaller case that #331 introduced.
- [ ] **RV-163** (Low–Medium, S, run) — a PGP private key is sent whole:
  `find_key_marker` (`src/ai/redact.rs:139`) wants a label that ends in
  `PRIVATE KEY`, and PGP writes `PRIVATE KEY BLOCK`.
- [ ] **RV-164** (Low–Medium, S, code) — after a suggestion with more steps to
  come, the next command sends the pane's last 200 lines
  (`src/app/ai_bridge.rs:364`), including output from before the question. The
  guide mentions the recent output, not that part. Fix: start at the question.
- [ ] **RV-165** (Low, S, code) — `~/.litty/config` may hold `ai-api-key` and is
  created with mode 0644 (`src/config.rs:1037`), so other accounts on the machine
  can read it. Fix: create it with 0600. Whether to tighten an existing file
  **needs decision**.

### History and memory

- [ ] **RV-166** (Medium, M, run) — the history popup records only the cursor's
  row, up to the cursor, as the command (`src/app/keyboard.rs:319`,
  `current_prompt_input`). A wrapped command leaves an entry such as
  `&& rm -rf old`, an edited one leaves its first half, and Enter in the popup
  runs it. Text typed at a program's visible question (`API key:`) becomes an
  entry too. Fix: record the whole input, and only while a prompt is ready.
- [ ] **RV-167** (Medium, S, run with real PTYs) — closing a tab or window gives
  memory back before the PTY reader has dropped the grid (`src/app/tabs.rs:194`,
  `:222`, `:321`, `src/app/mod.rs:363`). A full tab leaves 10 MB, six leave
  50 MB, until the next release; an idle app can stay above the 50 MB limit with
  all windows closed. One more release after the reader ended brought it back to
  0.5 MB or less. Fix: release again when the reader reports its end.

## 2. Medium, after that

- [ ] **RV-168** (Medium, S–M, run) — lines that scroll off a region which starts
  at the first row but ends above the last never reach the scrollback
  (`src/terminal/grid/storage.rs:237`): 0 rows kept instead of 16. Programs that
  pin a status line at the bottom lose their output.
- [ ] **RV-169** (Medium, S, code) — while an input method composes, for example
  a Telex word before its space, Cmd+V, Cmd+T and the other Cmd shortcuts are
  dropped without a sign (`src/app/window_event.rs:115`,
  `src/platform/macos/native/events.rs:185`). Check first in the app: type `ls`
  with Telex on, then press Cmd+T. Fix: commit the word, then handle the key, as
  Option-as-Alt already does.
- [ ] **RV-170** (Medium if confirmed, S, unconfirmed) — a word being composed may
  move to another tab or split when the user clicks there, and be committed into
  that shell (`src/app/window_event.rs:393`, `src/app/ime.rs`). Not checked:
  whether the input method commits by itself. Fix together with RV-169.
- [ ] **RV-171** (Medium, S, partly run) — with one tab, a press on the macOS
  title bar acts on the terminal's first row
  (`src/platform/macos/native/app.rs:377`, `src/render/renderer/mod.rs:722`). A
  double-click selects the word there and overwrites the clipboard, a single
  press clears the selection, and with the prompt on that row it can move the
  cursor. Fix: ignore presses outside the content view; check first whether AppKit
  takes the matching release.
- [ ] **RV-172** (Medium, S, code) — leaving a zoomed split by moving the focus
  keeps the full-tab size in the pane and its PTY (`src/app/tabs.rs:333`, `:356`),
  so its last rows, prompt included, are cut off. Fix: call `sync_size` there, as
  `toggle_split_zoom` does.
- [ ] **RV-173** (Medium, S, code) — a click on the Dock icon, or `open -a Litty`,
  brings up the oldest window and gives it the keyboard, not the one used last
  (`src/app/user_event.rs:71`, `src/platform/macos/app.rs:45`). Fix: leave visible
  windows alone; otherwise restore the last focused one.
- [ ] **RV-174** (Medium, S–M, run) — emoji in tab titles are never drawn, Litty's
  own bell mark (`src/app/window.rs:405`) included: the tab bar samples only the
  text atlas (`src/render/shaders/shader.metal:470`, `:566`). So the bell of a
  background tab leaves only a gap.
- [ ] **RV-175** (Medium for Bash users, S–M, run with Bash 3.2) — when a
  `PROMPT_COMMAND` hook sets `PS1`, as git-prompt and starship do, the prompt
  loses its marks and `yo` does nothing (`src/shell/litty.bash:80`, `:121`,
  `:124`). Fix: add the marks after the user's hooks.
- [ ] **RV-176** (Low–Medium, S, run) — in Bash 3.2 a `PROMPT_COMMAND` that ends
  in `;` gives a syntax error at every prompt and turns the integration off
  (`src/shell/litty.bash:121`).
- [ ] **RV-177** (Low–Medium, S, run on the grid) — `yo` typed in an inner shell
  that marks its prompt but does not load Litty's script, for example over SSH,
  makes the pane queue every key without a sign until Ctrl+C
  (`src/app/keyboard.rs:263`, `src/app/ai_bridge.rs:345`). Fix: end the request
  with a notice when a new prompt comes without the shell's report.
- [ ] **RV-178** (Low–Medium, S, run) — after a row filled to its last column, a
  sequence that does not move the cursor makes the next character overwrite that
  column (`src/terminal/grid/perform.rs:111`, `:605`): OSC 8 or 133 ended by ST,
  `tput sgr0`, `?25l`, `?2026l`, `CSI 6n`, DECSC and DECRC.
- [ ] **RV-179** (Low–Medium, S–M, run) — widening the window puts blanks into
  wrapped CJK or emoji text, also when copied, and find misses matches there
  (`src/terminal/grid/resize.rs:121`, `src/terminal/grid/selection.rs:536`).
  Vietnamese text is not affected.

## 3. Low priority

### Left behind on disk or in memory

- [ ] **RV-180** (Low, S, run) — quitting during an update leaves
  `.litty-update-<pid>-<n>` next to the app for good, up to a full copy of it
  (`src/update/install.rs:562`); a failed install leaves its download.
- [ ] **RV-181** (Low, S, run) — a Kitty upload that stops halfway keeps up to
  64 MB per pane until the next image command; Cmd+K does not free it
  (`src/terminal/graphics/kitty.rs:200`).
- [ ] **RV-182** (Low, S, run) — `curl` of a running AI request outlives a quit by
  up to 180 s (`src/ai/http.rs:74`).
- [ ] **RV-183** (Low, S, code) — each version leaves its shell scripts in
  `~/.cache/litty/shell-integration`
  (`src/terminal/shell_integration.rs:115`).

### AI and updates

- [ ] **RV-184** (Low, S, code) — an answer that needs more than 180 s never
  arrives and is asked for up to ten times (`src/ai/http.rs:81`, `:168`). Slow
  local models are affected; paid ones cost the repeats.
- [ ] **RV-185** (Low, S, run) — above 256 KiB of output the AI loses the newest
  lines, not the oldest (`src/terminal/grid/prompt.rs:151`).
- [ ] **RV-186** (Low, S, code) — the macOS fallback notification passes its text
  as an argument, so other accounts can read it in `ps`
  (`src/platform/process.rs:59`).
- [ ] **RV-187** (Low, S, code) — `+update` and `+check-update` ignore
  `auto-update-channel = tip` (`src/update/mod.rs:360`, `:386`), and
  `Version::parse` drops `-rc.N`, so a candidate is never offered the next one.
- [ ] **RV-188** (Low, S, code) — a failed manual update check puts the automatic
  one off by a day (`src/app/user_event.rs:100`).
- [ ] **RV-189** (Low, S, docs) — `docs/guide/installation.md:3` does not say that
  the macOS download is for Apple Silicon only.

### Terminal and history

- [ ] **RV-190** (Low, S, run) — Ctrl+U on a wrapped command deletes only the part
  on the cursor's row (`src/terminal/grid/prompt.rs:402`).
- [ ] **RV-191** (Low, S, run) — the 5 s limit for a string counts from its start,
  so a slow but live sixel or OSC 52 transfer is dropped without a word
  (`src/terminal/grid/perform.rs:553`, `src/terminal/grid/mod.rs:1031`, `:1048`).
- [ ] **RV-192** (Low, S–M, run) — images on the main screen do not move with the
  text when a region scrolls or lines are inserted
  (`src/terminal/grid/storage.rs:316`).
- [ ] **RV-193** (Low, S, run) — `: something; cmd` is read as a zsh timestamp
  line, so deleting `cmd` also deletes that entry (`src/terminal/history.rs:567`).
- [ ] **RV-194** (Low, S–M, run) — deleting an entry can cut a line out of a
  multi-line Bash entry when `HISTTIMEFORMAT` is set
  (`src/terminal/history.rs:533`, `:772`).
- [ ] **RV-195** (Low, S, code) — the `sudo` shell feature is accepted and
  documented (`src/config.rs:526`, `:1164`), but no script implements it.
  **Needs decision:** implement or remove.
- [ ] **RV-196** (Low, S, code) — an OSC 12 query ignores the configured
  `cursor-color` (`src/terminal/grid/colors.rs:418`).
- [ ] **RV-197** (Low, S, run) — CSI sequences with an intermediate other than `?`
  run as other commands, such as `CSI > T` and `CSI > 1 s`
  (`src/terminal/grid/perform.rs:188`).
- [ ] **RV-198** (Low, S, run) — Kitty `a=p,I=<n>` cannot place an image by its
  number (`src/terminal/graphics/kitty.rs`).

### App

- [ ] **RV-199** (Low, S, run) — while the AI works, Cmd chords without a binding
  are queued as plain keys: Cmd+S types `s` (`src/app/keyboard.rs:226`).
- [ ] **RV-200** (Low, S, code) — a mouse release goes to the pane under the
  pointer, not to the one that got the press (`src/app/pointer.rs:78`).
- [ ] **RV-201** (Low, S, code) — a tab torn off with the find box open keeps its
  highlights (`src/app/tab_tearoff.rs:192`, `src/app/state.rs:122`).
- [ ] **RV-202** (Low, S, code) — side mouse buttons are reported as the middle
  button (`src/platform/macos/native/events.rs:62`).
- [ ] **RV-203** (Low, S, code) — failing to open a tab, split or window is
  reported on stderr only (`src/app/tabs.rs:60`, `:98`, `:281`,
  `src/app/mod.rs:179`, `:336`).
- [ ] **RV-204** (Low, S, code) — a torn-off tab loses Secure Keyboard Entry
  (`src/app/window.rs:197`, `src/app/tab_tearoff.rs:17`). **Needs decision:** per
  window, as now, or for the whole app.

### Rendering

- [ ] **RV-205** (Low, S, run) — in a window wider than 256 columns, an unbroken
  run of 257 to 286 ASCII characters with punctuation loses what follows
  character 256 (`src/render/atlas/coretext.rs:429`,
  `src/render/atlas/shaper.rs:149`).
- [ ] **RV-206** (Low, S, run) — with stacked splits and the upper one scrolled by
  part of a row, the lower one's cursor and progress bar are drawn there again
  (`src/render/shaders/shader.metal:255`, `:326`).
- [ ] **RV-207** (Low, S, code) — programs keep the old pixel size after a change
  of display scale that leaves columns and rows as they were
  (`src/app/window.rs:733`).
- [ ] **RV-208** (Low, S, run) — strikethrough disappears over emoji
  (`src/render/shaders/shader.metal:598`).
- [ ] **RV-209** (Low, S, run) — a Kitty image with `z=2147483647` is never drawn
  (`src/render/renderer/frame.rs:771`, `:783`).
- [ ] **RV-210** (Low, S, run) — a `)` in a comment gets a valid custom shader
  refused (`src/render/postfx.rs:215`). Belongs to the custom-shader item in
  `ROADMAP.md`.
- [ ] **RV-211** (Low, S–M, run) — italic text is cut at the right edge of its
  cell: wide letters lose 10 to 16% of their ink at 14 pt on a Retina display
  (`src/render/atlas/raster.rs:165`).
- [ ] **RV-212** (Low, S, run) — dashed box lines (`┄ ┅ ┆ ┈ ╌ ╎`) are drawn solid
  (`src/render/atlas/sprites.rs:533`).
- [ ] **RV-213** (Low, S, run) — a font installed while Litty runs is not found
  until a restart, and only stderr says so (`src/render/fontdb.rs:11`).

### Performance

- [ ] **RV-214** (Low, M, run) — with a scrollback full of Kitty placeholders for
  deleted images, one scan holds the grid lock for 0.26 to 0.9 s, also on the UI
  thread at each resize step (`src/terminal/grid/images.rs:159`, `:253`). The
  limit stated for RV-63 is 30 to 100 times too low.
- [ ] **RV-215** (Low, S–M, run) — a flood of `ESC c` or `CSI 3 J` holds the lock
  for 75 to 390 ms per 8 KB (`src/terminal/grid/mod.rs:1300`,
  `src/terminal/grid/perform.rs:161`).
- [ ] **RV-216** (Low, M, run offscreen) — with more than about 4,096 different
  colour clusters on screen, frames never settle and the main thread stays busy
  (`src/render/atlas/mod.rs:850`).
- [ ] **RV-217** (Low, S–M, run) — with a full extras table, each new link or
  underline colour scans the scrollback, 95 to 112 ms per 8 KB
  (`src/terminal/grid/links.rs:271`).
- [ ] **RV-218** (Low, S, code) — benchmark checks that cannot fail for what they
  name (`src/bench.rs:780`, `:799`, `:1032`).

## 4. Improvements

- [ ] **RV-219** (M) — one tokenizer for `src/ai/redact.rs`. It took 15 fixes
  since `c8682ff`, each adding a form by hand. Best before RV-161.
- [ ] **RV-220** (M) — let each overlay builder return its rectangle and whether
  it is visible, so drawing and hit tests cannot disagree.

## Checked and found sound

- No growing leak: 300 real PTYs opened and closed left 0 file descriptors,
  threads and processes, and 1.6 MB, the same after 30 and after 300.
- 63,000 random grid rounds, and 300 of 300 random runs of incremental against
  full redraw, gave equal results.
- Redaction: no panic in about 388,000 random inputs, cost linear.
- The AI key goes to `curl` over stdin only, without redirects. Reading the
  clipboard through OSC 52 stays empty. The update's chain of trust holds.

## Not verified

- No request went to a real provider: RV-156 to RV-159 rest on the vendors'
  pages, the code and a local stub server.
- Nothing ran in a real window, so RV-169 to RV-173 come from the code. Memory
  and idle CPU with open windows were not measured (`+bench-ram` was not run).
- Linux was only compiled and linted, on `75aa151`.

## Done log

| Date | What | Result |
| --- | --- | --- |
| 2026-12-25 | Review: seven reviewers plus two challenge passes | 2 High, no Critical; one Low fault is new since 0.16.0 (#331, in RV-162) |
| 2026-12-25 | `cargo test` (macOS) on `352ee1a` | 1,678 passed, 0 failed, 24 ignored; `native_activation` and the 5 GPU tests passed on `75aa151` |
| 2026-12-25 | `cargo clippy --all-targets -- -D warnings` on `352ee1a`; Linux target check on `75aa151` | Clean |
