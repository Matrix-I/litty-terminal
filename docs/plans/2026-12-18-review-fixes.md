# Review fixes (2026-12-18)

Source: full-codebase review (6 reviewers + verifiers), then reproduction.
Repro tests (uncommitted) live in worktrees:
- `.claude/worktrees/agent-a17f8467c6718abe2` — `src/terminal/grid/tests.rs` (`repro_*`)
- `.claude/worktrees/agent-a7db7e8d8a11f92d3` — `history.rs`, `paste.rs`, `config.rs`, `app/window.rs`, `shell_integration.rs`, `pty.rs` (`repro_*`)

Each batch = one branch/PR; one commit per bug; each fix starts from its
failing regression test (CLAUDE.md). Verification gate per CLAUDE.md.

## Risk ranking

| # | Bug | Evidence | Impact | Likelihood | Prio |
|---|---|---|---|---|---|
| 1 | `terminal/history.rs:1082,1097,1119` match position from lowercased text indexes original `t_chars` | test panics: index 7 len 7 (`İİİİfoo`) | app abort (`panic = "abort"`, Cargo.toml:57); every keystroke scans all items (history.rs:205) | any history entry with `İ` etc. before a match | P0 |
| 2 | `platform/macos/window.rs:272` swizzles `sendEvent:`/`zoom:` on `NSWindow` itself | runtime test: NSPanel/NSOpenPanel/_NSAlertPanel IMPs replaced | all dialogs: zoom replaced, header double-click swallowed | every macOS user | P0 |
| 3 | `terminal/grid/perform.rs:450` OSC 133;B uses `abs_line(cur.row)` (subtracts display_offset) | test: mark 25 vs 30; `ai.command` = scrollback + `$ ls` | scrollback sent to AI provider; prompt range broken | scrolled back when prompt prints, AI on | P0 |
| 4 | `render/atlas/linux.rs:702` fontconfig + font file I/O under `pane.grid.lock()`; fallback face not cached | trace frame.rs:303 → linux.rs:662-707 | stalls PTY reader; violates lock invariant | default, CJK text | P1 |
| 5 | `terminal/grid/viewport.rs:94` Cmd+K on alt screen clears cluster table | test: 👨‍👩‍👧 → 🇻🇳 | wrong text render/copy/search | default (`GRAPHEME_DEFAULT = true`) | P1 |
| 6 | `terminal/graphics/kitty.rs:199,384,454` `t=f` existence/size oracle | test: OK vs EPERM | CWE-200, remote via SSH | always on | P1 (decision) |
| 7 | `paste.rs:31-43,120` C0 controls pass, no confirmation | test: 0x03 reaches PTY | control injection (Ctrl-C/D/U) | bracketed paste off only | P1 (decision) |
| 8 | `platform/linux/native/notify_bus.rs:479` blocking Hello on main thread | trace dbus.rs:248 | UI freeze up to ~25 s (libdbus default, inferred) | hung session bus | P1 |
| 9 | `terminal/grid/simd.rs:101` BitSet512 ignores ≥512 | test: tab → 599 not 520; row 550 not dirty | layout corruption, no repaint | >512 cols/rows | P2 |
| 10 | `terminal/shell_integration.rs:149` fixed `.tmp` name + OnceLock caches failure | test: 1 of 2 writers fails every round | integration off until restart | concurrent first run | P2 |
| 11 | `platform/macos/native/window.rs:690` passes 0 (NSCriticalRequest) | SDK header: Informational = 10 | Dock bounces until activated | every attention request | P3 |
| 12 | `terminal/grid/colors.rs:489` shift before length check | test panics (debug only) | debug crash | debug builds | P3 |
| 13 | `render/backend/linux_gpu/pass.rs:200-213` give-up submit not recorded in `in_flight` | trace | UAF window on upload buffers | error path only | P3 |
| 14 | `render/atlas/linux.rs:622` FT_Library leak on FT_New_Face failure | trace | slow leak | startup / reload | P3 |
| 15 | `config.rs:893` `nan` padding accepted | test | NaN initial size | user typo | P3 |
| 16 | `notify_bus.rs:295` signal sender never checked | trace | spoofed focus/select pane | same-session attacker | P3 |
| 17 | `platform/linux/native/x11.rs:739` Xft.dpi unbounded | trace (partial) | possible alloc abort | bad RESOURCE_MANAGER | P3 |

Dropped: `pty.rs:723` CLOEXEC (not reproduced; child closes fds ≥3; residual
macOS snapshot window → ROADMAP note); `app/ai_bridge.rs:100` (documented
behavior, docs/guide/ai-assistant.md:3).

## Batches

| Batch | Branch | Bugs | Route | Status |
|---|---|---|---|---|
| B1 | `fix/history-unicode-match` | 1 | bugfix-strict | done |
| B2 | `fix/macos-window-hooks` | 2, 11 | own plan (subclass instead of swizzle; headless IMP test) | done |
| B3 | `fix/grid-correctness` | 3, 5, 9, 12 | bugfix-strict per bug (9: allocate on resize, keep hot path alloc-free) | done |
| B5 | `fix/escape-hardening` | 6, 7 | blocked on decisions D1, D2 | done |
| B4 | `fix/linux-atlas-fallback` | 4, 14 | design choice first (resolve outside lock vs background thread) | done |
| B6 | `fix/linux-platform` | 8, 13, 16, 17 | bugfix-strict | done |
| B7 | `fix/small-robustness` | 10, 15 | bugfix-strict | done |

All batches shipped as one PR per issue: #163-#179, all merged (checked
2026-12-22). Details are under Progress.

Order: B1 → B2 → B3 → B5 → B4 → B6 → B7.

## Open decisions

- D1 Kitty `t=f`/`t=t`: recommended disable file transmission (keep `t=d`); alt: uniform reply.
- D2 Paste C0 without bracketed paste: recommended confirm like multi-line; alt: strip all but `\t\n\r`.
- D3 Linux verification: resolved 2026-12-18 — user installed rustup (Homebrew); toolchain 1.100.1 + `x86_64-unknown-linux-gnu` installed. `rustup run` still resolves Homebrew cargo first, so call the toolchain explicitly (outside sandbox):
  `T=~/.rustup/toolchains/1.100.1-aarch64-apple-darwin/bin; RUSTC=$T/rustc $T/cargo check --target x86_64-unknown-linux-gnu`
  This is a check only; running Linux tests (B4, B6) still needs a container or the CI xvfb job.

## Progress

- 2026-12-18: plan written; B1 started.
- 2026-12-18: goal changed to one PR per issue (batches above are now grouping only). Decisions defaulted to the recommendations: D1 disable kitty t=f/t=t, D2 confirm paste with C0 when bracketed paste is off.
- #1 → PR #163 (fix/history-unicode-match).
- Round 1 in progress (worktrees): #3, #5, #9, #11, #12, #15.

## Progress (2026-12-19)
All 17 ranked issues have a PR (PTY CLOEXEC, outside the 17-issue ranking, was dropped: not reproducible).
Merged: #163-#179 (#179 is issue #4, atlas fallback off the grid lock).
Follow-ups (not fixed): portal.rs:272 blocking bus open at startup; GetNameOwner to close the
residual D-Bus reply race; drag-and-drop bypasses paste confirmation; macOS CTFontCreateForString
and Linux EMOJI_FONT lookup under the grid lock; C1 chars invisible in paste preview.

## Follow-up round (2026-12-19)
Merged: #180 C1 preview (DnD investigated: no fix needed), #181 GetNameOwner trust, #182 async portal,
#183 portal sender check, #184 Linux emoji font off lock.
Open: #185 macOS CoreText fallback off lock (+ per-thread deferral counter), #186 TEST_GPU in tests.
Pending ship: scratchpad/followup-coretext-line.patch (coretext_line + cached_ct_base_font off lock),
made against origin/fix/macos-coretext-fallback-off-lock (fb3dabb): apply onto main after #185 merges,
then gate + PR "fix(macos): typeset coretext lines outside the grid lock" (msg in agent report; trade-off:
new emoji/cluster blank one frame, all after zoom). Needs opus review (visible trade-off).
Listed, not fixed: shape_ascii_run / rasterize_cluster_primary cascade edge cases, SizedFonts::get_or_create,
FALLBACK_FACES mutex held during resolve.
Workflow: ship via scratchpad/ship.sh <worktree> <branch> <msg> <body> (outside sandbox); clean merged worktrees.
Update: #185, #186 merged. #187 opened (coretext_line + base font off lock; reviewed twice, multi-window livelock fixed).
main CI re-run after #186: all green (macOS cancels were cancel-in-progress / runner queue, not failures).
Open item (next session): investigate the 4 listed CoreText spots (shape_ascii_run, rasterize_cluster_primary,
SizedFonts::get_or_create, FALLBACK_FACES mutex during resolve) on top of #187: measure first-use cost with a probe,
fix only what blocks (>~1 ms or touches disk), one PR each. First attempt's agent hung ~90 min (probe/test with no
timeout) and was stopped with no result: give commands an explicit timeout next time.
#188 opened: shape_ascii_run cmap check (only real one of the 4; others measured NO-FIX). Remaining after merge: nothing; listed one-time costs (first CG draw ~8 ms, first fallback-face draw ~1 ms).
First-draw costs: NO-FIX (already outside the lock: Atlas::new preload_ascii; fallback first draws in resolve_deferred unlocked redraw). Residual: first CTLine on locked path 0.4-0.7 ms once (<1 ms threshold, not fixed).
#189 opened: warm first CTLine in Atlas::new (first locked call 290-520 us -> 5-13 us). After merge: nothing left.
#189 merged; review: 2 low findings (test covers only shape_ascii_run half; warm-up no-op if primary lacks '=' or '>'), not fixed.
#190 (test: warm-up cluster half), #191 (fix: warm-up uses covered chars, stacked on #190) opened.
#192 merged (#190 closed: included via #191 squash). All done.
