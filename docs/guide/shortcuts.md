# Default Shortcuts

Litty provides complete shortcut parity across macOS and Linux, adhering strictly to terminal conventions on each platform:

| Action | macOS (`Cmd`) | Linux (`Ctrl` / `Super`) | Notes |
| :--- | :--- | :--- | :--- |
| **New tab** *(inherits active CWD)* | <kbd>Cmd</kbd> + <kbd>T</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> *(or <kbd>Super</kbd> + <kbd>T</kbd>)* | Preserves bare `Ctrl+T` (transpose/fzf) |
| **New window** *(inherits active CWD)* | <kbd>Cmd</kbd> + <kbd>N</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>N</kbd> *(or <kbd>Super</kbd> + <kbd>N</kbd>)* | Preserves bare `Ctrl+N` (history) |
| **Close active pane / tab** | <kbd>Cmd</kbd> + <kbd>W</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>W</kbd> *(or <kbd>Super</kbd> + <kbd>W</kbd>)* | Closes active split pane; closes tab if last pane remaining |
| **Split pane right (Vertical)** | <kbd>Cmd</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> *(or <kbd>Super</kbd> + <kbd>D</kbd>)* | Splits active pane vertically with hairline divider |
| **Split pane down (Horizontal)** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>E</kbd> / <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>D</kbd> / <kbd>Super</kbd> + <kbd>Shift</kbd> + <kbd>D</kbd> | Splits active pane horizontally |
| **Toggle split zoom** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>Enter</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Enter</kbd> *(or <kbd>Super</kbd> + <kbd>Shift</kbd> + <kbd>Enter</kbd>)* | Expands active split to fill window; press again to restore |
| **Equalize split sizes** | <kbd>Cmd</kbd> + <kbd>Option</kbd> + <kbd>=</kbd> *(or <kbd>Cmd</kbd> + <kbd>Ctrl</kbd> + <kbd>=</kbd>)* | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>=</kbd> *(or <kbd>Super</kbd> + <kbd>Alt</kbd> + <kbd>=</kbd>)* | Resets all split dividers in current tab to equal ratios |
| **Navigate splits / tabs** | <kbd>Cmd</kbd> + <kbd>←</kbd> / <kbd>→</kbd> / <kbd>↑</kbd> / <kbd>↓</kbd> *(or + <kbd>Option</kbd>)* | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + Arrows *(or <kbd>Super</kbd> + Arrows)* | Spatial focus navigation (falls back to cycling tabs at edge) |
| **Cycle splits (Prev / Next)** | <kbd>Cmd</kbd> + <kbd>[</kbd> / <kbd>]</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>[</kbd> / <kbd>]</kbd> *(or <kbd>Super</kbd> + <kbd>[</kbd> / <kbd>]</kbd>)* | Cycles focus across split panes in active tab |
| **Resize active split** | <kbd>Cmd</kbd> + <kbd>Ctrl</kbd> + Arrows | <kbd>Super</kbd> + <kbd>Ctrl</kbd> + Arrows / <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Shift</kbd> + Arrows | Moves the active pane's split divider one cell in the arrow's direction; each resized pane briefly shows its new size (`cols × rows`) |
| **Quit Litty** | <kbd>Cmd</kbd> + <kbd>Q</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Q</kbd> *(or <kbd>Super</kbd> + <kbd>Q</kbd>)* | Preserves bare `Ctrl+Q` (XON flow control) |
| **Minimize window** | <kbd>Cmd</kbd> + <kbd>M</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>M</kbd> *(or <kbd>Super</kbd> + <kbd>M</kbd>)* | Preserves bare `Ctrl+M` (Enter / Carriage return) |
| **Toggle full screen** | <kbd>Ctrl</kbd> + <kbd>Cmd</kbd> + <kbd>F</kbd> | <kbd>F11</kbd> | On Linux, `keybind = f11=unbind` sends F11 to the program again |
| **Cycle tabs (Prev / Next)** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>[</kbd> / <kbd>]</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>[</kbd> / <kbd>]</kbd> | Circular tab switching |
| **Cycle tabs (Next / Prev)** | <kbd>Ctrl</kbd> + <kbd>Tab</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Tab</kbd> *(or <kbd>Ctrl</kbd> + <kbd>PageDown</kbd> / <kbd>PageUp</kbd>)* | <kbd>Ctrl</kbd> + <kbd>Tab</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Tab</kbd> *(or <kbd>Ctrl</kbd> + <kbd>PageDown</kbd> / <kbd>PageUp</kbd>)* | Cross-platform standard |
| **Navigate tabs (Left / Right)** | <kbd>Cmd</kbd> + <kbd>Option</kbd> + <kbd>←</kbd> / <kbd>→</kbd> | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>←</kbd> / <kbd>→</kbd> *(or <kbd>Super</kbd> + <kbd>Alt</kbd>)* | Direct spatial switching |
| **Jump to tab 1..9** | <kbd>Cmd</kbd> + <kbd>1</kbd> .. <kbd>9</kbd> | <kbd>Ctrl</kbd> + <kbd>1</kbd> .. <kbd>9</kbd>, <kbd>Alt</kbd> + <kbd>1</kbd> .. <kbd>9</kbd> | Matches `^1`..`^9` badges; `9` jumps to last tab |
| **Copy selection** | <kbd>Cmd</kbd> + <kbd>C</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>C</kbd> *(or <kbd>Super</kbd> + <kbd>C</kbd>, <kbd>Ctrl</kbd> + <kbd>Insert</kbd>)* | Preserves `Ctrl+C` (SIGINT) |
| **Paste clipboard** | <kbd>Cmd</kbd> + <kbd>V</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>V</kbd> *(or <kbd>Super</kbd> + <kbd>V</kbd>, <kbd>Shift</kbd> + <kbd>Insert</kbd>)* | Bracketed paste aware; preserves `Ctrl+V` (literal escape). On Linux, selecting text also sets the PRIMARY selection and middle-click pastes it |
| **Zoom in (+1.0 pt)** | <kbd>Cmd</kbd> + <kbd>+</kbd> / <kbd>=</kbd> | <kbd>Ctrl</kbd> + <kbd>+</kbd> / <kbd>=</kbd> *(with/without Shift, or Super)* | Font size clamps between 6.0 – 72.0 pt |
| **Zoom out (-1.0 pt)** | <kbd>Cmd</kbd> + <kbd>-</kbd> | <kbd>Ctrl</kbd> + <kbd>-</kbd> / <kbd>_</kbd> *(with/without Shift, or Super)* | Font size clamps between 6.0 – 72.0 pt |
| **Reset zoom** | <kbd>Cmd</kbd> + <kbd>0</kbd> | <kbd>Ctrl</kbd> + <kbd>0</kbd> *(with/without Shift, or Super)* | Resets to configured default font size |
| **Open config editor** | <kbd>Cmd</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>,</kbd> *(or <kbd>Super</kbd> + <kbd>,</kbd>)* | Opens `~/.litty/config` with `open -t` (macOS, default text editor) or `xdg-open` (Linux, the desktop's text-file handler); `$EDITOR` is not used |
| **Reload config file** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>,</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>,</kbd> | Live reload without losing shell session |
| **Open URL or path** | <kbd>Cmd</kbd> + <kbd>Click</kbd> | <kbd>Ctrl</kbd> + <kbd>Click</kbd> *(or <kbd>Super</kbd> + <kbd>Click</kbd>)* | Opens in default browser / editor via `open` or `xdg-open` |
| **Hover URL preview** | <kbd>Cmd</kbd> + <kbd>Mouse Move</kbd> | <kbd>Ctrl</kbd> + <kbd>Mouse Move</kbd> *(or <kbd>Super</kbd>)* | Underlines URL and displays preview pill |
| **Jump to previous / next prompt** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>↑</kbd> / <kbd>↓</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>↑</kbd> / <kbd>↓</kbd> | Scrolls between shell prompts (needs shell integration) |
| **Select last command output** | <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>O</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>O</kbd> | Selects and copies the output of the last command (needs shell integration) |
| **Terminal inspector** | <kbd>Cmd</kbd> + <kbd>Option</kbd> + <kbd>I</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>I</kbd> *(or <kbd>Super</kbd> + <kbd>Alt</kbd> + <kbd>I</kbd>)* | Debug overlay: modes, protocols, cell under the mouse, last key's bytes |
| **Select all** | <kbd>Cmd</kbd> + <kbd>A</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>A</kbd> *(or <kbd>Super</kbd> + <kbd>A</kbd>)* | Selects all scrollback and screen text; copy with <kbd>Cmd</kbd>/<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>C</kbd>. Preserves bare `Ctrl+A` (beginning of line) |
| **Extend selection** | <kbd>Shift</kbd> + <kbd>Click</kbd> / <kbd>Drag</kbd> | <kbd>Shift</kbd> + <kbd>Click</kbd> / <kbd>Drag</kbd> | Moves the nearest end of the current selection to the mouse and copies it |
| **Select text in mouse apps** | <kbd>Shift</kbd> + <kbd>Drag</kbd> | <kbd>Shift</kbd> + <kbd>Drag</kbd> | Bypasses mouse reporting in vim/tmux/htop to select and copy locally |
| **Click to position cursor** | <kbd>Mouse Left Click</kbd> | <kbd>Mouse Left Click</kbd> | Repositions cursor to clicked character on active command line (Unicode & wide-char aligned) |
| **Jump word backward / forward** | <kbd>Option</kbd> + <kbd>←</kbd> / <kbd>→</kbd> | <kbd>Ctrl</kbd> + <kbd>←</kbd> / <kbd>→</kbd> *(or <kbd>Alt</kbd> + Arrows)* | Jumps cursor backward/forward by word (`\x1bb` / `\x1bf`). On macOS, strictly `Option+Arrows` to avoid Mission Control Spaces collision |
| **Delete before cursor** | <kbd>Ctrl</kbd> + <kbd>U</kbd> | <kbd>Ctrl</kbd> + <kbd>U</kbd> | Prompt-aware deletion from prompt to cursor (preserves prompt & text after cursor; preserves Vim scroll in alt screen) |
| **Delete after cursor** | <kbd>Ctrl</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>K</kbd> | Deletes all text from cursor to end of command line (`kill-line`) |
| **Clear screen & scrollback** | <kbd>Cmd</kbd> + <kbd>K</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>K</kbd> | Clears scrollback history buffer and redraws prompt at top (matches Terminal.app / iTerm2 / Ghostty) |
| **CLI History Search** | <kbd>Ctrl</kbd> + <kbd>R</kbd> *(or <kbd>Cmd</kbd> + <kbd>R</kbd>)* | <kbd>Ctrl</kbd> + <kbd>R</kbd> *(or <kbd>Super</kbd> + <kbd>R</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>R</kbd>)* | Built-in fuzzy history search; `Enter`: execute, `Tab`: insert, `Ctrl+R` / `Alt+S`: sort by relevance or recency (on macOS `Alt+S` needs [`macos-option-as-alt`](configuration.md)), `Esc`: close; preserves vim redo; paste (`Cmd+V` / `Ctrl+Shift+V` / `Super+V` / `Shift+Insert`) fills the query |
| **Find in Terminal** | <kbd>Cmd</kbd> + <kbd>F</kbd> | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>F</kbd> *(or <kbd>Super</kbd> + <kbd>F</kbd>)* | Regex search box (top-right); `Enter`/`↑`: older match, `Shift+Enter`/`↓`: newer, `Ctrl+R` / `Alt+R`: toggle regex/literal (on macOS `Alt+R` needs [`macos-option-as-alt`](configuration.md)), `Esc`: close |
| **Scroll history locally** | <kbd>Shift</kbd> + <kbd>PageUp</kbd> / <kbd>PageDown</kbd> | <kbd>Shift</kbd> + <kbd>PageUp</kbd> / <kbd>PageDown</kbd> | Scrolls active tab's scrollback buffer |

## Non-Latin layouts and Option

- On a layout that types no Latin letters (Russian, Greek, Hebrew, Arabic),
  <kbd>Ctrl</kbd> and <kbd>Cmd</kbd>/<kbd>Super</kbd> shortcuts, including
  control keys such as <kbd>Ctrl</kbd> + <kbd>C</kbd>, follow the key's Latin
  letter: the one the system reports, else the one at that position on a US
  keyboard. A `keybind` for the typed letter still wins. A program using the
  Kitty keyboard protocol's disambiguate or report-all-keys mode gets the
  letter typed. A key that types ASCII punctuation on such a layout, such as
  Greek or Hebrew <kbd>Q</kbd>, follows its letter too.
- On macOS, <kbd>Option</kbd> types the layout's character unless
  [`macos-option-as-alt`](configuration.md) is set. Then <kbd>Option</kbd> +
  <kbd>B</kbd> / <kbd>F</kbd> / <kbd>D</kbd> reach the shell as Alt (with
  `left` or `right`, only from that Option key).

## Linux shortcuts that take shell keys

These Linux defaults use keys that shells and editors also use:

- <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>-</kbd> zooms out, so it does not
  reach the shell as <kbd>Ctrl</kbd> + <kbd>_</kbd> (undo).
  <kbd>Ctrl</kbd> + <kbd>/</kbd> still sends the same byte.
- With two or more tabs, <kbd>Alt</kbd> + <kbd>1</kbd> .. <kbd>9</kbd> (the
  shell's digit argument) and <kbd>Ctrl</kbd> + <kbd>1</kbd> .. <kbd>9</kbd>
  select tabs. That includes <kbd>Ctrl</kbd> + <kbd>6</kbd>, which otherwise
  sends <kbd>Ctrl</kbd> + <kbd>^</kbd> (vim's alternate file). With one tab
  these keys reach the program.

To give a key back, unbind it in `~/.litty/config`, for example:

```
keybind = ctrl+shift+-=unbind
keybind = alt+1=unbind
keybind = ctrl+6=unbind
```

## Linux desktop clashes (GNOME, Ubuntu)

The desktop handles some shortcuts before Litty sees them. On Ubuntu 26.04
(GNOME 50, default settings) these Linux defaults never reach Litty:

| Litty action | Taken shortcut | What the desktop does instead |
|---|---|---|
| Navigate splits / tabs | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + Arrows | Switches workspace |
| Navigate splits / tabs | <kbd>Super</kbd> + Arrows | Tiles or maximizes the window (Ubuntu's Tiling Assistant; plain GNOME leaves these free) |
| Navigate splits / tabs | <kbd>Super</kbd> + <kbd>Alt</kbd> + Arrows | Switches workspace (←/→) or the overview (↑/↓) |
| Resize active split | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Shift</kbd> + Arrows | Moves the window to another workspace |

Alternatives that the desktop leaves alone:

- Navigate splits / tabs: <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Super</kbd> + Arrows
  (Litty accepts Super held with the <kbd>Ctrl</kbd> + <kbd>Alt</kbd> shortcut).
- Cycle splits: <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>[</kbd> / <kbd>]</kbd>.
- Cycle tabs: <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>[</kbd> / <kbd>]</kbd> or <kbd>Ctrl</kbd> + <kbd>Tab</kbd>.
- Resize active split: <kbd>Super</kbd> + <kbd>Ctrl</kbd> + Arrows.

To use other keys, bind `goto_split:<direction>` in `~/.litty/config` (see
[keybinding actions](keybinding-actions.md)); replace the trigger with the
keys you want:

```
keybind = ctrl+super+alt+left=goto_split:left
keybind = ctrl+super+alt+right=goto_split:right
keybind = ctrl+super+alt+up=goto_split:up
keybind = ctrl+super+alt+down=goto_split:down
```

Or free the desktop shortcut in GNOME Settings → Keyboard → View and
Customize Shortcuts.

---

Back to the [README](../../README.md).
