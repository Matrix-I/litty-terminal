# Toggle Full Screen Implementation Plan
> **For agentic workers:** REQUIRED SUB-SKILL: subagent-driven-strict or executing-plans-strict. Tasks are `### Task N: <name>`; steps use `- [ ]`.

**Goal:** a bindable `toggle_fullscreen` action on macOS and Linux, and a default key for it on Linux (F11), where Litty has no way into full screen today (RV-27).
**Architecture:** `keymap::Action::ToggleFullscreen` → `run_action` → `platform::gui::Window::set_fullscreen`, next to `set_minimized` / `set_maximized`. Linux already has the backend calls (X11 `_NET_WM_STATE`, Wayland `xdg_toplevel`), macOS gets one. No ADR.
**Tech Stack:** Rust; AppKit; X11; Wayland.
**Branch:** `feat/toggle-fullscreen`, planned on `af3c088`, moved to the current `origin/main` before Task 1.
**Plan review:** Approved, round 4 (the user asked for the extra round); rejected: none

## Confirmed Requirements
- The action is named `toggle_fullscreen` (RV-27 in `docs/plans/2026-12-22-project-review-backlog.md`).
- The default key on Linux is bare F11 (user, 2026-12-23). Accepted cost: programs in the terminal no longer receive F11 by default; `keybind = f11=unbind` gives it back.
- macOS gets no new default key: Ctrl+Cmd+F already works through the View menu (user, same question).

## Decision Log
- F11 as the Linux default → not posted: the project has no ticket for this item; it goes into the PR description.

## Scope Map
Invariant: `toggle_fullscreen` enters full screen when the window is not in it and leaves it when it is, on every platform and window system Litty supports.
- Built-in key table, `src/keymap.rs` `resolve_named` → in (Task 1)
- User `keybind` parsing, `src/keymap.rs` `parse_binding` → in (Task 1)
- Key with the find box or history bar open: both use `resolve` through `effective_action` → in (Task 1, test)
- Dispatch, `src/app/actions.rs` `run_action` and `run_tab_action` → in (Task 1)
- No window open (macOS), `windowless_action` → in (Task 1): ignored, like Minimize
- `Window::set_fullscreen` on macOS, X11 and Wayland → in (Task 1)
- macOS menu item "Enter Full Screen" → out: works today and calls the same AppKit selector
- State after the window system changes it on its own → none: `is_fullscreen` reads the style mask on macOS and the reported state on Linux, not a flag Litty sets
- Title band shown in full screen on Linux, and its double click and drag → out (follow-up: hide the band in full screen; outside requested scope). Full screen through the window manager's own shortcut looks the same today
- A `fullscreen` config option for new windows → out (follow-up; outside requested scope)

## Impact Map
- `keymap::Action` (new variant) → the matches over it: `run_action`, `run_tab_action` (exhaustive, new arm), `windowless_action` (falls to `Ignore`) → intended (Task 1)
- `resolve(Linux, F11, no modifiers)` → keyboard handler, `find_box_key`, `history_bar_action` / before `None`, the program gets `CSI 23 ~`; after `ToggleFullscreen` → intended (Task 1, tests)
- `resolve(Linux, F11 with a modifier)` and `resolve(MacOs, F11)` → unchanged, still sent to the program (Task 1, test)
- Linux `Window::set_fullscreen` → no caller before, signature unchanged

## Existing Data & States
- A user `keybind = f11=...` → still wins over the default: user bindings are looked up first (Task 1, test with `unbind`)
- Window already in full screen through the window manager or the macOS menu → the action leaves it, because it reads the reported state (Task 3, macOS check)
- Maximized window → goes to full screen and back to maximized; the window system keeps that state (Task 3, macOS zoomed window; not checked on Linux)
- Window manager that refuses or ignores the request → nothing changes, Litty records only the reported state (existing test `requesting_fullscreen_waits_for_the_window_manager`, `src/platform/linux/native/window.rs:637`)

## Global Constraints
- Rules: `CLAUDE.md` (root) and the user's global `CLAUDE.md`. Both platforms must compile; keybinding changes need tests for both platforms in `src/keymap.rs`.
- Verification commands: CLAUDE.md "Verification". Never run `cargo fmt`.
- Implementers do not commit; the orchestrator commits (signed) and opens one PR.

## Technical Defaults
- One accepted name, `toggle_fullscreen` — Ghostty's name, and the backlog's.
- Holding the key repeats the action, as for every other toggle (`toggle_split_zoom`, `inspector`) — no special case.
- macOS sends `toggleFullScreen:` only when the wanted state differs from the current one — AppKit has no setter, and this keeps `set_fullscreen(bool)` honest.
- Leaving out a unit test for the one-line dispatch arm: it needs a real window, and full screen on macOS animates onto its own Space, so it cannot run in `cargo test`. Task 2 checks it end to end on X11 and Wayland, Task 3 on macOS.

## Risks & Rollback
- Programs on Linux that use F11 lose it by default → documented with the `unbind` line → revert the `resolve_named` arm.
- `toggleFullScreen:` called inside a key handler could call back into the app → window callbacks only queue events (`src/platform/macos/native/app.rs:189`) and the live-resize pump uses `try_borrow_mut` (`app.rs:70`) → checked in Task 3 → revert the commit.
- Platform gap: CI sends no full screen request on X11 or Wayland (the X11 test at `x11.rs:2190` is not in its list, and there is no window manager or compositor) → Task 2 adds both to the container smoke scripts, which are run by hand (`scripts/linux/test.sh`) → revert the commit.
- No persisted data, no format change.

### Task 1: Add the toggle_fullscreen action

**Type:** feature · **Test level:** unit (`src/keymap.rs`, `src/app/actions.rs`)
**Files:** `src/keymap.rs` (enum :38-79, `resolve_named` :202-220, `parse_binding` :354, tests), `src/app/actions.rs` (:93, :233, test :298), `src/platform/gui.rs` (after `is_fullscreen`, :468), `src/platform/macos/native/window.rs` (after `is_fullscreen`, :618), `src/platform/linux/native/window.rs` (:337-341), `docs/guide/keybinding-actions.md`, `docs/guide/shortcuts.md`, `ROADMAP.md` (:172)
**Interfaces:** Consumes: Linux `Window::set_fullscreen(&self, bool)`. Produces: `Action::ToggleFullscreen`; `platform::gui::Window::set_fullscreen(&self, fullscreen: bool)`; macOS native `Window::set_fullscreen(&self, fullscreen: bool)`.

- [x] Write the failing tests. In `src/keymap.rs` tests, after `linux_insert_copy_paste_matches_gnome_terminal`:

```rust
    #[test]
    fn full_screen_is_plain_f11_on_linux_only() {
        let f11 = Key::Named(NamedKey::F11);
        assert_eq!(linux(&f11, NONE), Some(Action::ToggleFullscreen));
        assert_eq!(resolve(Platform::Linux, &f11, NONE, true), Some(Action::ToggleFullscreen), "alternate screen");
        let shift = Mods { shift: true, ..NONE };
        let alt = Mods { alt: true, ..NONE };
        for m in [shift, alt, CTRL, CTRL_SHIFT, CTRL_ALT, CMD, CMD_SHIFT] {
            assert_eq!(linux(&f11, m), None, "{m:?} + F11 belongs to the program");
        }
        // macOS has Ctrl+Cmd+F in the View menu.
        for m in [NONE, shift, alt, CTRL, CMD] {
            assert_eq!(mac(&f11, m), None, "{m:?} + F11 on macOS");
        }
    }

    #[test]
    fn full_screen_key_works_in_the_find_box_and_history_bar() {
        let f11 = Key::Named(NamedKey::F11);
        assert_eq!(
            find_box_key(Platform::Linux, &[], &f11, &f11, NONE, false),
            FindBoxKey::Box(Some(Action::ToggleFullscreen))
        );
        assert_eq!(history_bar_action(Platform::Linux, &[], &f11, &f11, NONE), Some(Action::ToggleFullscreen));
    }

    #[test]
    fn unbinding_f11_gives_it_back_to_the_program() {
        let f11 = Key::Named(NamedKey::F11);
        let binds = vec![(parse_trigger("f11").unwrap(), parse_binding("unbind").unwrap())];
        let user = user_binding(&binds, &f11, &f11, NONE);
        assert_eq!(user, Some(&Binding::Unbind));
        assert_eq!(effective_action(user, linux(&f11, NONE)), None);
        assert_eq!(encode(Platform::Linux, &f11, None, NONE, false), Some(b"\x1b[23~".to_vec()));
    }
```

  In `parses_user_key_bindings`, after the `new_window` line:

```rust
        assert_eq!(parse_binding("toggle_fullscreen").unwrap(), Binding::Action(Action::ToggleFullscreen));
```

  In `src/app/actions.rs`, `windowless_actions_ignore_window_and_tab_commands`: add `A::ToggleFullscreen` after `A::Minimize` in the list.

- [x] Run `cargo test --offline --bin litty full_screen`. Expect a compile error: no variant `ToggleFullscreen`. Then add only the enum variant (next step, first item) plus the no-op arm in `run_tab_action`, run `cargo test --offline --bin litty keymap`, and expect the new tests to fail on `None` instead of `ToggleFullscreen` and on `unknown action`. The unbind test passes already at this point: it pins existing behavior.

- [x] Implement.

  `src/keymap.rs`, enum, after `Minimize`:

```rust
    /// Enter full screen, or leave it.
    ToggleFullscreen,
```

  `resolve_named`, after the two `NamedKey::Insert` arms:

```rust
        // macOS has Ctrl+Cmd+F in the View menu.
        NamedKey::F11 if !mac && m.only(false, false, false, false) => Some(Action::ToggleFullscreen),
```

  `parse_binding`, after the `toggle_minimize` arm:

```rust
        "toggle_fullscreen" => Action::ToggleFullscreen,
```

  `src/app/actions.rs`, `run_action`, after `A::Minimize`:

```rust
        A::ToggleFullscreen => s.window.set_fullscreen(!s.window.is_fullscreen()),
```

  and `A::ToggleFullscreen` after `A::Minimize` in the no-op arm of `run_tab_action`.

  `src/platform/gui.rs`, after `is_fullscreen`:

```rust
    /// Ask the window system to enter or leave full screen. It may take a
    /// moment or refuse; `is_fullscreen` tells what it did.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        match &self.0 {
            #[cfg(target_os = "macos")]
            WindowInner::Native(w) => w.set_fullscreen(fullscreen),
            #[cfg(target_os = "linux")]
            WindowInner::NativeLinux(w) => w.set_fullscreen(fullscreen),
        }
    }
```

  `src/platform/macos/native/window.rs`, after `is_fullscreen`:

```rust
    /// AppKit only has a toggle, so ask for it when the state differs.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        if self.is_fullscreen() == fullscreen {
            return;
        }
        // SAFETY: self.inner holds a live NSWindow/NSView (released only in Drop), messaged on the main thread.
        unsafe {
            msg_send!(self.inner.ns_window, c"toggleFullScreen:", std::ptr::null_mut::<c_void>() => Id);
        }
    }
```

  `src/platform/linux/native/window.rs`, `set_fullscreen`: remove `#[allow(dead_code)]` and make the comment:

```rust
    /// Ask the window manager for fullscreen. The state is only recorded
    /// when the window manager reports it through `observe`: it may refuse
    /// or ignore the request.
```

- [x] Run `cargo test --offline --bin litty` for `keymap` and `actions`. Expect all to pass. Run `cargo check --target x86_64-unknown-linux-gnu`: no warning.

- [x] Update the docs.

  `docs/guide/keybinding-actions.md`, after the `toggle_minimize` row:

```markdown
| `toggle_fullscreen` | Enter or leave full screen |
```

  `docs/guide/shortcuts.md`, after the "Minimize window" row:

```markdown
| **Toggle full screen** | <kbd>Ctrl</kbd> + <kbd>Cmd</kbd> + <kbd>F</kbd> | <kbd>F11</kbd> | On Linux, `keybind = f11=unbind` sends F11 to the program again |
```

  `ROADMAP.md:172`: replace `; no app action calls it yet.` with `; the \`toggle_fullscreen\` action calls it (F11 on Linux).` (plain backticks in the file).

- [x] Ready to commit: the files above and this plan — `feat(keymap): add a toggle_fullscreen action, F11 on Linux`

### Task 2: Check F11 on X11 and Wayland in the container smoke scripts

**Type:** feature (test only) · **Test level:** e2e, a real window manager and a real compositor
**Files:** `scripts/linux/x11_smoke.py` (after the "closed window is destroyed" check, :164-165), `scripts/linux/wayland_sway_smoke.py` (imports :21; after the "title band follows" print, before `quit_flag.touch()`), `scripts/linux/README.md`
**Interfaces:** Consumes: the Linux default F11 from Task 1. Produces: nothing.

- [x] In `x11_smoke.py`, after `run('xdotool', 'windowactivate', '--sync', normal)` that follows the "closed window is destroyed" print, add:

```python

            def full_screen():
                return '_NET_WM_STATE_FULLSCREEN' in run('xprop', '-id', normal, '_NET_WM_STATE').stdout

            # Full screen is the window manager's to grant, so its property is
            # the evidence. The key is Litty's: the program must not see it.
            assert not full_screen(), 'the window starts out of full screen'
            for entered in [True, False]:
                sent = press('F11')
                assert sent == b'', f'F11 reached the program: {sent!r}'
                wait_for(full_screen, lambda on: on == entered, f'full screen {entered} after F11')
            print('PASS X11 F11 enters and leaves full screen', flush=True)
```

- [x] In `wayland_sway_smoke.py`, add `import json` before `import os`, and before `quit_flag.touch()` add:

```python
            def full_screen():
                """sway's `fullscreen_mode` of Litty's window: 0 none, 1 workspace."""
                tree = subprocess.run(['swaymsg', '-s', str(ipc), '-t', 'get_tree'], env=env, check=True,
                                      timeout=20, stdout=subprocess.PIPE).stdout
                nodes = [json.loads(tree)]
                for node in nodes:
                    nodes += node.get('nodes', []) + node.get('floating_nodes', [])
                return [node['fullscreen_mode'] for node in nodes if node.get('pid') == app.pid]

            assert full_screen() == [0], full_screen()
            for mode in [1, 0]:
                typing('-k', 'F11')
                wait_for(full_screen, lambda modes: modes == [mode], f'fullscreen_mode {mode} after F11')
            print('PASS Wayland F11 enters and leaves full screen', flush=True)

```

  and to the list in the module docstring, after the decorations item: `- full screen: F11 enters and leaves it, as sway's own tree reports.`

- [x] In `scripts/linux/README.md`, add `full screen` to what the sway test and the X11 probe verify: `fractional scale, full screen` in the parenthesis about `wayland_sway_smoke.py`, and `window close, full screen, and Kitty lock modifier encoding` for the X11 probe.
- [x] Run `python3 -m py_compile` on both files (remove the `__pycache__` it leaves).
- [x] RED, run by the orchestrator in a container engine: `git worktree add --detach <scratch>/red af3c088`, copy the two changed smoke scripts into it, and run `bash scripts/linux/test.sh` there. Its keymap tests have no F11 case, so the run reaches the smoke scripts and stops at X11 with `F11 reached the program: b'\x1b[23~'` (or its Kitty form). That stops `run.sh` before sway, so run sway on its own in the image just built (`runtime=podman` or `runtime=docker`, the engine `test.sh` picked):

```sh
"$runtime" run --rm --init --memory=3g --shm-size=256m --pids-limit=512 \
    -v litty-linux-target:/workspace/target -v litty-linux-registry:/usr/local/cargo/registry \
    -e WGPU_BACKEND=vulkan -e SHELL=/bin/bash localhost/litty-linux-test:local \
    bash -c 'cargo build --locked && python3 scripts/linux/wayland_sway_smoke.py target/debug/litty'
```

  Expect `fullscreen_mode 1 after F11: [0]`. Then remove that worktree, and drop the binary built from the old code, which Cargo would take as fresh in the shared volume:

```sh
"$runtime" run --rm -v litty-linux-target:/workspace/target localhost/litty-linux-test:local cargo clean -p litty
```
  - Note: run on af65589, both failures as expected.
- [x] GREEN, run by the orchestrator: `bash scripts/linux/test.sh` in this worktree. The whole script passes, with both new PASS lines. If no engine can be started, report RED and GREEN as not verified.
  - Note: `test.sh` stops at clippy on arm64 Linux, on `main` too (`xim.rs:383`), so its steps were run one by one with that lint allowed. All smoke checks pass. Two render tests fail, the same two as on `main`.
- [x] Ready to commit with Task 1.

### Task 3: Verification & Docs

**Type:** docs · **Files:** none beyond Tasks 1 and 2. RED: n/a — no executable behavior, checked by the commands below.

- [x] Run the CLAUDE.md verification list: `cargo check`, `cargo check --target x86_64-unknown-linux-gnu`, `cargo test` (outside the sandbox), `cargo clippy --all-targets -- -D warnings`, `git diff --check`. Expect no failure and no warning.
- [ ] End to end on macOS with a temporary HOME whose config has `keybind = ctrl+shift+f=toggle_fullscreen` (F11 itself is Show Desktop on macOS): the key enters full screen and the grid grows (`stty size` before and after); the key again returns to the first size; entering through the View menu and leaving with the key works; the same from a zoomed window; no crash and no frozen window. If synthetic keys are not possible, report NOT RUNNABLE and give the user that config line and the key to press.
  - Note: open. The screen was locked, so macOS completed no full screen transition, not even one sent straight to AppKit. The key does reach `toggleFullScreen:` without a crash.
- [x] `README.md`: no change, it only links to `docs/guide`. The backlog item is ticked by the orchestrator after the merge.
- [x] The PR description lists the two follow-ups of the Scope Map (title band in full screen on Linux, `fullscreen` option for new windows), says that CI runs the keymap tests (`.github/workflows/ci.yml:92-97`) but not the smoke scripts, and gives their local result. A real Linux desktop stays a manual check.
- [x] Final gate: read the full diff; one independent review of the branch; fix or report its findings.
