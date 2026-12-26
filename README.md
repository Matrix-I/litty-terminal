# Litty Terminal ⚡

[![Build Status](https://img.shields.io/badge/build-passing-brightgreen.svg)]()
[![Version](https://img.shields.io/badge/version-0.17.0-blue.svg)]()
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Linux-blue.svg)]()
[![GPU Backend](https://img.shields.io/badge/GPU-Metal%20%7C%20Vulkan-orange.svg)]()
[![Idle CPU](https://img.shields.io/badge/idle%20CPU-0.0%25-green.svg)]()
[![Idle RAM](https://img.shields.io/badge/idle%20RAM-24MB-success.svg)]()
[![Binary Size](https://img.shields.io/badge/binary-%3C%2010MB-informational.svg)]()
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**Litty** is an ultra-fast, lightweight, GPU-accelerated terminal emulator written in Rust. It aims for low input latency and a small memory footprint without sacrificing modern developer ergonomics. On macOS, a synthetic keystroke to GPU-completed frame took 6.6–7.1 ms (median, machine under load) when last measured, on v0.11.1; see [Performance](docs/development/performance.md).

---

## ⚡ Highlights

- **Native GPU rendering** on Metal (macOS) and Vulkan (Linux): the whole grid in a single instanced draw call.
- **12-byte cells in a zero-allocation ring buffer**, so heavy output never thrashes the heap.
- **0.0% idle CPU** and 75 MB idle footprint with one window, 24 MB with all windows closed (event-driven; macOS figures. On Linux: ~67 MB RSS / ~21 MB PSS with one window; see [Performance](docs/development/performance.md) for how each number is measured).
- **Ghostty-compatible configuration** with live reload. Extreme cell adjustments are automatically capped at 2,048 pixels per dimension to keep the glyph atlas valid.
- **Tabs, windows and splits** that inherit the working directory; on macOS each new pane starts its shell through `login(1)` and shows `Last login`, as in Terminal.app (silence it with `~/.hushlogin`; see [Shell](docs/guide/updates-and-cli.md#shell) for exceptions). Drag a tab title left or right to reorder tabs within a window, or drag it away from the tab bar to pull it out into a new window that follows the pointer, and move it over another window's tab bar to merge it there, as in Chrome.
- **Opt-in process reuse on macOS and Linux**: `litty +reuse` (or `--reuse`) opens a new window in the newest eligible Litty process at the invoking directory. Ordinary launches remain independent. On Wayland the launcher's activation token is passed along so the compositor can focus the new window. See [CLI commands](docs/guide/updates-and-cli.md).
- **Native macOS notifications**: packaged builds use Litty's app identity for OSC 9 / OSC 777 notifications, with verified delivery and click routing to their originating live pane. Notifications play a sound, which System Settings can turn off. If permission is denied or unavailable, the standalone helper shows them without click routing. Forwarded clicks between processes may select the pane without bringing its window forward on macOS 14+. A notification that relaunches a fully exited app opens one fresh window. See [notifications](docs/guide/notifications.md) for permissions, examples and current validation limits.
- **Linux notification clicks**: OSC 9 / OSC 777 notifications go to the desktop's notification server over D-Bus. Clicking one brings back its window and selects the pane that sent it; the compositor's focus policy decides whether the window is raised. Without a session bus or notification server, `notify-send` shows them without click routing. See [notifications](docs/guide/notifications.md).
- **Native Wayland preview** with `LITTY_BACKEND=wayland`: keyboard, pointer, fractional scaling, client decorations, text-input-v3 IME, clipboard/primary selection, file drops, frame-callback occlusion and compositor-approved activation, with local dead keys/Compose that survive compositor keymap updates. X11 remains the default. See the [validation results](docs/validation/wayland-integrated-2026-11-14.md) and [live KDE follow-up](docs/validation/wayland-kde-2026-11-15.md) for tested coverage and remaining checks.
- **Seamless title bar on Linux**: the window has no native frame; its title bar is drawn in the terminal's background color with minimize / maximize / close buttons, drag-to-move, double-click to maximize and resizable edges.
- **Built-in history search, regex find, click-to-position cursor and hyperlink detection.** Cmd/Ctrl+Click opens web, `mailto:` and `ftp(s)` links (also when they wrap onto several rows), folders and common text, source, document and media files; other files (scripts, apps, installers, `.terminal`, `.webloc`, files without an extension) are only revealed in their folder, and OSC 8 `file://` links from other hosts are ignored.
- **Double-click text selection** follows Ghostty's word boundaries (whitespace and ``'"│`|:;,()[]{}<>$``) and selects the complete token across automatically wrapped lines. Double-clicking a selected single-row token again widens it to the line.
- **Automatic shell integration** (zsh, bash, fish, nushell, elvish) and the **Kitty keyboard / graphics protocols**, Sixel, and Unicode text: color emoji, double-width CJK, combining marks, right-to-left Hebrew and Arabic. Devanagari and other scripts that need complex shaping are [not fully supported yet](docs/guide/features.md#terminal-features-known-limits).
- **`yo` AI shell assistant** with multiple providers, including local Ollama.
- **Safer paste and updates**: clipboard LF/CRLF line endings become terminal Enter bytes, multi-line pastes, and pastes with control characters such as Ctrl-C or Ctrl-D (TAB excepted), into programs without bracketed paste ask first (`paste-confirm`), while escape filtering remains active. Input-method text with a line break, escape or control character (e.g. an IME clipboard addon) is pasted the same way. Updates require a signed manifest bound to the exact release tag; macOS app updates stage and sign the complete bundle before an atomic swap. See [Updates](docs/guide/updates-and-cli.md).


See [Features](docs/guide/features.md) for the full list. macOS is the primary platform;
the maintainer reports that [Linux is not yet stable](ROADMAP.md#current-platform-priority-2026-11-16).

---

## 🚀 Quick Start

Download the [latest release](https://github.com/Matrix-I/litty-terminal/releases/latest), then follow the [installation guide](docs/guide/installation.md). On Debian/Ubuntu, install the `.deb` by the name of the file you downloaded, such as `sudo apt install ./litty_0.14.1_amd64.deb`, to add Litty to your applications menu with its icon. Fedora users install the `.rpm` the same way, such as `sudo dnf install ./litty-0.14.1-1.x86_64.rpm`. A wildcard such as `./litty_*_amd64.deb` also matches older downloads in the same directory. To build from source:

```bash
git clone https://github.com/Matrix-I/litty-terminal.git
cd litty-terminal
cargo build --release
```

Press <kbd>Cmd</kbd> + <kbd>,</kbd> (macOS) or <kbd>Ctrl</kbd> + <kbd>,</kbd> (Linux) inside Litty to create and open `~/.litty/config`.

---

## 📚 Documentation

| Topic | Description |
| :--- | :--- |
| [Features](docs/guide/features.md) | Everything Litty can do: rendering, input protocols, Unicode, images, themes |
| [Performance & Memory Footprint](docs/development/performance.md) | Comparison with other terminals and engine microbenchmarks |
| [Architecture](docs/development/architecture.md) | PTY reader / render thread design |
| [Default Shortcuts](docs/guide/shortcuts.md) | macOS and Linux shortcut matrix |
| [Configuration](docs/guide/configuration.md) | Config file location, option reference, example config |
| [Keybinding Actions](docs/guide/keybinding-actions.md) | Actions available to `keybind = trigger=action` |
| [AI Shell Assistance (`yo`)](docs/guide/ai-assistant.md) | Providers, keys and workflow |
| [Auto-Update & CLI Commands](docs/guide/updates-and-cli.md) | `litty +update`, `litty -e`, `--version`, `--help`, channels, background checks |
| [Installation](docs/guide/installation.md) | Pre-built macOS and Linux binaries |
| [Building & Packaging](docs/development/building.md) | Build from source, macOS app bundle and DMG, Linux .deb/.rpm |
| [Release process](docs/development/release.md) | Maintainer release checklist |
| [Validation reports](docs/validation/) | Test and benchmark reports (AI live validation, Linux container run, scroll fix) |
| [Plans](docs/plans/) | Per-release plans and historical records (see also `ROADMAP.md`) |

---

## 📄 License

This project is licensed under the [MIT License](LICENSE).
