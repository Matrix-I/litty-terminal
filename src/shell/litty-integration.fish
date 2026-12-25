# Litty shell integration for fish, loaded from vendor_conf.d through the
# XDG_DATA_DIRS entry Litty adds: OSC 133 prompt / command marks, OSC 7
# working directory and, per LITTY_SHELL_INTEGRATION_FEATURES, a bar cursor.

# The pane's token tells this shell's marks from those that a program prints.
# Taken out of the environment, and not exported. Without one, in a shell that
# Litty did not start, the AI assistant stays off.
if set -q LITTY_PANE_TOKEN
    set -gu __litty_token "$LITTY_PANE_TOKEN"
    set -e LITTY_PANE_TOKEN
end
set -q __litty_token; or set -gu __litty_token ''
status is-interactive; or exit 0
set -q __litty_loaded; and exit 0
set -g __litty_loaded 1

# Do not leak Litty's data dir to programs started from this shell.
if set -q LITTY_SHELL_INTEGRATION_XDG_DIR
    # Before fish 4.10 this is one `:`-separated string, not a list; quoting
    # joins the list of later versions back into that form.
    set -l dirs (string split : -- "$XDG_DATA_DIRS")
    set -l idx (contains -i -- $LITTY_SHELL_INTEGRATION_XDG_DIR $dirs)
    and set -e dirs[$idx]
    if test -n "$dirs"
        set -gx XDG_DATA_DIRS (string join : -- $dirs)
    else
        set -e XDG_DATA_DIRS
    end
    set -e LITTY_SHELL_INTEGRATION_XDG_DIR
end

function __litty_has
    set -l feats "$LITTY_SHELL_INTEGRATION_FEATURES"
    contains -- $argv[1] (string split , -- "$feats")
end

function __litty_prompt_start --on-event fish_prompt
    set -l ret $status
    if set -q __litty_running
        printf '\e]133;D;%s\a' $ret
        set -e __litty_running
    end
    set -l _litty_pwd (string replace -ra '[[:cntrl:]]' '' -- $PWD)
    # `%` goes first so the later escapes are not encoded again; `;` would
    # split the sequence.
    set _litty_pwd (string replace -a '%' '%25' -- $_litty_pwd)
    set _litty_pwd (string replace -a ' ' '%20' -- $_litty_pwd)
    set _litty_pwd (string replace -a ';' '%3B' -- $_litty_pwd)
    printf '\e]7;file://%s%s\a' (string replace -ra '[[:cntrl:]]' '' -- (prompt_hostname)) $_litty_pwd
    __litty_has cursor; and printf '\e[5 q'
    # The marks from here until the next command starts (`133;C`) are this shell's.
    test -n "$__litty_token"; and printf '\e]778;%s;prompt\a' "$__litty_token"
    printf '\e]133;A\a'
end

function __litty_preexec --on-event fish_preexec
    __litty_has cursor; and printf '\e[0 q'
    printf '\e]133;C\a'
    set -g __litty_running 1
end

# Mark the end of the prompt (start of the command input) after fish_prompt, as
# fish itself does from version 4.
if functions -q fish_prompt; and not functions -q __litty_original_fish_prompt
    functions -c fish_prompt __litty_original_fish_prompt
    function fish_prompt
        __litty_original_fish_prompt
        printf '\e]133;B\a'
    end
end


function __litty_yo_emit
    set -l payload (printf '%s' "$argv[1]" | command base64 | string join '')
    printf '\e]778;%s;yo;%s\a' "$__litty_token" "$payload"
end
# The trigger word comes from the `ai-trigger` config key; empty means off.
set -g __litty_trigger yo
set -q LITTY_AI_TRIGGER; and set __litty_trigger "$LITTY_AI_TRIGGER"
string match -rq '^[A-Za-z_][A-Za-z0-9_-]*$' -- "$__litty_trigger"; or set __litty_trigger ''
test -n "$__litty_token"; or set __litty_trigger ''
if test -n "$__litty_trigger"
    function $__litty_trigger
        __litty_yo_emit (string join ' ' -- $argv)
    end
end
function __litty_yo_accept
    set -l line (commandline --current-buffer | string collect)
    if test -n "$__litty_trigger"; and string match -rq "^$__litty_trigger(\\s|\$)" -- "$line"
        printf '\r\n%s\r\n' "$line"
        commandline --replace ''
        __litty_yo_emit (string replace -r "^$__litty_trigger\\s*" '' -- "$line")
    end
    commandline -f execute
end
# What Litty types next is text, not vi commands; only the vi bindings have an
# insert mode to go to.
function __litty_insert_mode
    if contains -- "$fish_key_bindings" fish_vi_key_bindings fish_hybrid_key_bindings
        set fish_bind_mode insert
    end
end
function __litty_repaint
    __litty_insert_mode
    commandline -f repaint
end
# Throws away a line that Litty takes over at Enter. fish's own Ctrl+C clears it
# without a new prompt, which Litty waits for.
function __litty_abort_line
    __litty_insert_mode
    commandline -f cancel-commandline
end
# Vi mode has its own maps, and `bind` alone binds only the default one.
for mode in default insert visual
    bind -M $mode \r __litty_yo_accept
    bind -M $mode \n __litty_yo_accept
    bind -M $mode \e\[24\;8~ __litty_repaint
    bind -M $mode \e\[24\;7~ __litty_abort_line
end

if test -n "$__litty_token"
    printf '\e]778;%s;init;abort-chord\a' "$__litty_token"
end
