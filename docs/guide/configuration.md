# Configuration

Litty reads its configuration from:
```text
~/.litty/config
```

- Press <kbd>Cmd</kbd> + <kbd>,</kbd> (macOS) or <kbd>Ctrl</kbd> + <kbd>,</kbd> (Linux) inside Litty to create a documented template and open it. macOS opens the file in the default text editor (`open -t`); Linux opens it with the desktop's handler for text files (`xdg-open`). `$EDITOR` is not used.
- Press <kbd>Cmd</kbd> + <kbd>Shift</kbd> + <kbd>,</kbd> / <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>,</kbd> to live-reload.
- Configuration is also **automatically reloaded on window focus** whenever the file is modified on disk. Opening a new window reloads it in the other windows too.
- A line Litty cannot use is skipped, and the rest of the file still applies. The skipped lines are listed in a box in the window (closed by any key) and on stderr.
- The file can hold an API key (`ai-api-key`), so Litty creates it readable and writable by you only (mode `0600`). When it reads an existing file that has a key and that other users can read, it changes the mode to `0600`, also behind a symlink. If it cannot (for example because the file belongs to another user), it says so and loads the file anyway. A file without a key keeps its mode. Copies you make yourself are not checked.
- Litty maintains full syntax compatibility with Ghostty configuration keys and loads custom themes from `~/.litty/themes` or `~/.config/ghostty/themes`.

## Configuration Reference (ConfigMap)

| Category | Option Key | Type / Accepted Values | Default | Description |
| :--- | :--- | :--- | :--- | :--- |
| **Window & Layout** | `window-width` | Integer $\ge 10$ | `None` (auto) | Initial terminal width in grid columns (must be set with `window-height`); on Linux, kept when the display scale changes, until the window is resized |
| | `window-height` | Integer $\ge 4$ | `None` (auto) | Initial terminal height in grid rows (must be set with `window-width`) |
| | `background-opacity` | Float `0.0` .. `1.0` | `1.0` | Window transparency (0 = transparent, 1 = opaque) |
| | `background-blur` | `true`, `false`, or uint `0`..`255` | `0` (off) | macOS vibrancy blur radius behind transparent windows (`true` = 20 pt). Alias: `background-blur-radius` |
| | `window-colorspace` | `srgb`, `display-p3` | `srgb` | Surface rendering color space (macOS) |
| | `window-border-style` | `none`, `visible` | `none` | Border around the window (macOS only; no-op on Linux) |
| | `window-border-thickness` | uint `0`..`255` | `0` | Border thickness in points; shown only with `window-border-style = visible` (macOS only) |
| | `window-padding-x` | Float (points) or `left,right` | `4.0` | Horizontal padding between window edge and terminal grid |
| | `window-padding-y` | Float (points) or `top,bottom` | `4.0` | Vertical padding between window edge and terminal grid |
| | `window-padding-balance` | `true`, `false` | `false` | Spread leftover window margin pixels evenly around the grid |
| | `macos-native-tabs` | `true`, `false` | `false` | Use macOS native NSWindow tab bar instead of built-in GPU tab bar |
| | `title` | String | Shell CWD / Title | Force a fixed window title instead of the running program's |
| **Fonts & Typography** | `font-family` | String (name or file path) | System monospace | Monospace font family. Repeatable to define fallback chain in priority order. A font installed while Litty runs is found when the next window opens or the configuration is reloaded, also for characters that had no font until then |
| | `font-size` | Float `6.0` .. `72.0` | `14.0` | Base font size in points (<kbd>Cmd+0</kbd> resets to this size) |
| | `adjust-cell-width` | Percentage (`10%`) or px (`-1`, `2`) | `None` | Adjust cell width metric; resulting raster cell width is clamped to 1–2,048 pixels |
| | `adjust-cell-height` | Percentage (`10%`) or px (`-1`, `2`) | `None` | Adjust cell height / line spacing; resulting raster cell height is clamped to 1–2,048 pixels |
| | `font-thicken` | `true`, `false` | `false` | Enable synthetic bold/thickening for thin fonts |
| | `font-feature` | Comma-separated or repeatable | None | OpenType font features (e.g. `-calt`, `ss01`, `liga=0`) |
| | `grapheme-width-method` | `unicode`, `legacy`, `wcswidth` | `unicode` | `unicode` enables DEC mode 2027 (emoji ZWJ clustering); `legacy` is 1 cell/codepoint |
| **Colors & Themes** | `background` | `#rrggbb` or named color | `#000000` | Default terminal background color |
| | `foreground` | `#rrggbb` or named color | `#e6e6e6` | Default terminal foreground color |
| | `theme` | Theme name or `light:X,dark:Y` | `None` | Color theme (861 bundled; dynamic light/dark OS switching supported) |
| | `palette` | `N=color` (0..15) | Default 16-color | Override specific ANSI palette index (`palette = 1=#ff0000`) |
| | `cursor-color` | `#rrggbb` | `foreground` | Initial cursor color (OSC 12 dynamically overrides per terminal) |
| | `selection-background` | `#rrggbb` | Default blue | Background fill for selected text |
| | `selection-foreground` | `#rrggbb` | Default light | Text color for selected text |
| | `minimum-contrast` | Float `1.0` .. `21.0` | `1.0` (off) | Enforce WCAG minimum contrast ratio between text & background |
| **Cursor & Mouse** | `cursor-style` | `block`, `bar`, `underline`, `block_hollow` | `block` | Initial cursor shape |
| | `cursor-style-blink` | `true`, `false`, or empty | Unset (app-set) | Cursor blinking state (`true`/`false` force overrides) |
| | `mouse-hide-while-typing` | `true`, `false` | `false` | Automatically hide cursor pointer when keystrokes occur |
| | `mouse-scroll-multiplier` | Float or `precision:P,discrete:D` | `precision:1,discrete:3` | Scroll speed factor for trackpads (precision) and wheels (discrete) |
| | `copy-on-select` | `true`, `false`, `clipboard` | `true` | Automatically copy text selection to system clipboard on mouse release |
| | `clipboard-write` | `true`, `allow`, `false`, `deny` | `true` | Allow programs to write to system clipboard via OSC 52 |
| | `paste-confirm` | `true`, `false` | `true` | Ask before a multi-line paste, or a paste with control characters such as Ctrl-C or Ctrl-D (TAB excepted), into a program without bracketed paste (including such input-method text); `false` pastes without asking (it can run commands) |
| **Shell Integration** | `shell-integration` | `detect`, `zsh`, `bash`, `fish`, `nushell`, `elvish`, `none` | `detect` | Automatic shell prompt mark and CWD reporting injection |
| | `shell-integration-features` | Comma-separated: `cursor`, `title` (or `no-*`) | `cursor,title` | Injected shell features (`cursor` sets bar prompt cursor; `title` reports the directory at the prompt and the running command: zsh, bash, elvish) |
| **Splits & Scrollback** | `scrollback-limit` | Integer (bytes) | `10000000` | Scrollback memory per terminal in bytes, as in Ghostty (about 10,400 lines at 80 columns) |
| | `unfocused-split-opacity` | Float `0.15` .. `1.0` | `0.7` | Opacity/dim factor applied to inactive split panes |
| | `unfocused-split-fill` | `#rrggbb` | Background | Color inactive splits fade toward |
| | `confirm-close-surface` | `true` (alias `running`), `false` (alias `never`), `always` | `true` | When to ask before closing: `true` only while a program other than the shell is running, `always` every time, `false` not at all |
| **Bell & Notifications** | `bell-features` | Comma-separated: `system`, `attention`, `title`, `audio`, `border` | `attention,title` | Actions triggered on terminal `BEL` (`\a`); `system` plays the macOS alert sound (no-op on Linux), `audio` plays `bell-audio-path` |
| | `bell-audio-path` | Path to audio file | `None` | Sound file for `bell-features = audio`; without it `audio` is silent |
| | `bell-audio-volume` | Float `0.0` .. `1.0` | `0.5` | Bell audio playback volume |
| **Shaders & Effects** | `custom-shader` | Path to GLSL file (repeatable) | None | Shadertoy GLSL post-processing shader pass (chains in file order). `mainImage` gets `iResolution`, `iTime`, `iTimeDelta`, `iFrame`, `iMouse`, `iDate` and `iChannel0` (the previous pass). The GLSL is compiled by [naga](https://github.com/gfx-rs/wgpu/tree/trunk/naga), in a short-lived Litty process of its own. A shader that does not compile, that makes that process fail, or that takes longer than 2 s to compile, the GPU driver's part included (4 s for all shaders together), is skipped; so is anything but a regular file of up to 1 MB. It is reported once, in the window's box of config problems and with its full path on stderr; compile errors name the line in your file. A config reload loads a corrected shader file, also when the config itself is the same, and tries a shader that ran out of time again; the driver goes on compiling such a shader in the background, so a reload can load it once that is done. Not supported, on macOS and Linux: a sampler as a function parameter (use `iChannel0` in the function itself), `iChannel1` to `iChannel3`, `iChannelResolution`, variables named `flat` or `smooth`, and some valid GLSL that naga rejects, such as `mat2(vec4)`, `vec4(bool)`, a function that does not end in a `return` (also one that only returns from inside `for (;;)`), or an array sized by a `const int N` of the same function (`float w[N];` works with a global `N`). Both sides of a logical AND (`&&`) or OR are always evaluated: when the right side changes something, as in `if (uv.x > 0.5 && bump(v))` where `bump` has an `inout` or `out` parameter, or as `i++` does, write a nested `if` instead. Code that only Metal accepts no longer compiles on macOS, such as `fmod` or a number assigned to a vector (`vec3 c = 0.5;`). Translations are kept while Litty runs, so after it was updated, moved or deleted, shaders it has loaded keep loading in new windows; on macOS, restart it for a new or edited one |
| | `custom-shader-animation` | `true` (focused), `false` (off), `always` | `true` | Animation frame loop policy for custom GLSL shaders |
| **Keybindings & Actions** | `keybind` | `trigger=action`, `trigger=text:<val>`, `trigger=unbind`, `clear` | Defaults | Custom shortcut mapping (Ghostty syntax) |
| | `macos-option-as-alt` | `true`, `false`, `left`, `right` | `false` | Option types the layout's character (such as `@` on a German layout). `true` makes both Option keys act as Alt, `left` or `right` only that one. Without it, Option composes a character, so `Alt+S` in the history bar and `Alt+R` in the find box do not match (macOS only; no-op on Linux) |
| **Auto Update** | `auto-update` | `check`, `download`, `off` (`false`) | `check` | GitHub self-update checking and downloading policy |
| | `auto-update-channel` | `stable`, `tip` | `stable` | Update release channel (`tip` includes prereleases) |

`link-url`, `adjust-cursor-thickness`, `window-inherit-working-directory` and `alpha-blending` are accepted so that a Ghostty config loads without errors, but have no effect.

## Example `~/.litty/config`

```ini
# Font Configuration
font-family = "SF Mono"
font-family = "MesloLGS NF"
font-family = "Symbols Nerd Font Mono"
font-size = 14.0

# Window Appearance
background-opacity = 0.92
background-blur = 20
window-colorspace = "display-p3"
# window-width = 120
# window-height = 36

# Colors & Palette
background = #121316
foreground = #e6e6e6
# any name from `litty +list-themes`
# theme = "Catppuccin Mocha"
# theme = light:Horizon Bright,dark:Dracula

# Cursor
# "block", "bar", "underline", "block_hollow"
cursor-style = "block"
cursor-style-blink = true

# Mouse & Scrolling
mouse-hide-while-typing = true
mouse-scroll-multiplier = precision:1.0,discrete:3.0

# Shell Integration
# "detect", "zsh", "bash", "fish", "nushell", "elvish", "none"
shell-integration = "detect"
shell-integration-features = "cursor,title"

# Padding & Layout
window-padding-x = 8
window-padding-y = 6
window-padding-balance = true

# Colors & Behavior
# cursor-color = #f38ba8
# selection-background = #3d59a1
# selection-foreground = #ffffff
# copy-on-select = true
# paste-confirm = true
# title = Work
# bell-features = border,audio,no-attention
# macOS (afplay)
# bell-audio-path = /System/Library/Sounds/Glass.aiff
# Linux (paplay)
# bell-audio-path = /usr/share/sounds/freedesktop/stereo/bell.oga
# ligatures are on with fonts that have them; also ss01, liga=0
# font-feature = -calt
# or pixels: 2 / -1; also adjust-cell-width
# adjust-cell-height = 10%
# font-thicken = true
# unicode (DEC mode 2027) or legacy
# grapheme-width-method = unicode
# Ghostty/Shadertoy GLSL; repeat to chain
# custom-shader = ~/.litty/shaders/crt.glsl
# Cmd+T opens native macOS window tabs
# macos-native-tabs = false
# ask before closing: true (default, alias running), false (alias never), always
# confirm-close-surface = true
# bytes, as in Ghostty (default)
# scrollback-limit = 10000000
# fade inactive splits (0.15 - 1.0)
# unfocused-split-opacity = 0.7
# unfocused-split-fill = #000000
# force readable text (1 = off, 21 = black/white)
# minimum-contrast = 1.1

# Auto Update
# "check" (default), "download", or "off"
auto-update = "check"
# "stable" (default) or "tip"
auto-update-channel = "stable"

# Key bindings (Ghostty syntax; the last match wins, `keybind = clear` drops them all)
keybind = cmd+t=new_split:right
keybind = ctrl+shift+h=text:hello\n
keybind = cmd+d=unbind

# true, left or right: Option acts as Alt
# macos-option-as-alt = false
```

## Environment

| Variable | Values | Effect |
|---|---|---|
| `LITTY_BACKEND` | `x11` (default), `wayland` | Linux window system. `wayland` opens native Wayland windows (falls back to X11 if the compositor cannot be reached); it is a preview: keyboard, mouse, fractional scaling, Litty's own title bar (moving and resizing the window), text-input-v3 IME (checked with IBus Unikey Telex on GNOME), local dead keys/Compose (preserved across keymap replacements), clipboard/primary selection, local file drops, frame-callback occlusion and compositor-approved activation work; GNOME and KDE live checks plus Weston/sway/KWin headless checks have passed, while full desktop acceptance remains open. KDE coverage includes Telex, clipboard/primary, Dolphin drops, pointer move/resize and live scaling; see the [KDE report](../validation/wayland-kde-2026-11-15.md). See the [validation report](../validation/wayland-integrated-2026-11-14.md) and [Wayland checklist](../plans/wayland-backend.md#acceptance-checklist). |
| `LITTY_FONT` | Path to a font file | Primary font used when no configured `font-family` resolves; tried before the platform default fonts. |
| `LITTY_FONT_SIZE` | Number, clamped to `6.0`..`72.0` | Default font size in points, replaced by `font-size` when the config sets it; an unparsable value falls back to `14.0`. |
| `XDG_ACTIVATION_TOKEN` | Opaque launcher token | Linux Wayland only. Used once to request activation of the first window, then removed from the environment before any shell or helper is spawned. Focus and attention remain subject to compositor policy. |

## See also

- [Keybinding actions](keybinding-actions.md)
- [AI shell assistance](ai-assistant.md)

---

Back to the [README](../../README.md).
