# Litty shell integration for nushell (0.101+), loaded from
# `$XDG_DATA_DIRS/nushell/vendor/autoload` after config.nu. Nushell emits the
# OSC 133 prompt / command marks and OSC 7 itself; turn them on, plus the
# window title and a bar cursor per LITTY_SHELL_INTEGRATION_FEATURES.

# Do not leak Litty's data dir to programs started from this shell.
let litty_xdg = $env.LITTY_SHELL_INTEGRATION_XDG_DIR?
if ($litty_xdg | is-not-empty) {
    let ours = $litty_xdg
    let rest = ($env.XDG_DATA_DIRS? | default "" | split row (char esep) | where $it != $ours and $it != "")
    if ($rest | is-empty) { hide-env XDG_DATA_DIRS } else { $env.XDG_DATA_DIRS = ($rest | str join (char esep)) }
    if ($env.LITTY_SHELL_INTEGRATION_XDG_DIR? | is-not-empty) { hide-env LITTY_SHELL_INTEGRATION_XDG_DIR }
}

$env.config.shell_integration.osc133 = true
$env.config.shell_integration.osc7 = true

let litty_raw_features = ($env.LITTY_SHELL_INTEGRATION_FEATURES? | default "")
let litty_features = ($litty_raw_features | split row ",")
if "title" in $litty_features {
    $env.config.shell_integration.osc2 = true
}
if "cursor" in $litty_features {
    $env.config.cursor_shape.emacs = "line"
    $env.config.cursor_shape.vi_insert = "line"
}


# Litty intercepts unquoted trigger input before Nushell parses punctuation.
# This function also supports a normally parsed, explicitly quoted `yo`. A
# command name cannot be chosen at runtime, so it exists under its default name
# only: with another or no trigger configured it hands `yo` to the real command.
def --env --wrapped yo [...rest: string] {
    if ($env.LITTY_AI_TRIGGER? | default "yo") != "yo" {
        ^yo ...$rest
        return
    }
    let payload = ($rest | str join ' ' | encode base64)
    print -n $"(char -i 27)]778;yo;($payload)(char bel)"
}
# Up to 0.117 nushell prints `133;B` in front of the prompt indicator, so Litty
# is told the indicators to tell them from the input. The user's settings are
# only read.
if (version).major == 0 and (version).minor < 118 {
    $env.config.hooks.pre_prompt = ($env.config.hooks.pre_prompt? | default [] | append {||
        let indicators = if $env.config.edit_mode == "vi" {
            [$env.PROMPT_INDICATOR_VI_INSERT? $env.PROMPT_INDICATOR_VI_NORMAL?]
        } else {
            [$env.PROMPT_INDICATOR?]
        }
        let shown = ($indicators
            | each {|it| if ($it | describe) == "closure" { do $it } else { $it } }
            | each {|it| $it | into string | ansi strip | encode base64 }
            | str join ";")
        print -n $"(char -i 27)]778;indicator;($shown)(char bel)"
    })
}
# `char escape` no longer exists in newer Nushell; ESC is `char -i 27`.
# `winch`: after an AI answer Litty asks for a new prompt with SIGWINCH, not
# with a key binding. Text that Litty draws is unknown to the line editor, which
# then repaints where the prompt was (over the answer), or, from 0.118, writes
# nothing when its own screen content has not changed.
print -n $"(char -i 27)]778;init;direct;winch(char bel)"
