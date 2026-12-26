# Litty shell integration for zsh: OSC 133 prompt / command marks, OSC 7
# working directory and, per LITTY_SHELL_INTEGRATION_FEATURES, a bar cursor
# at the prompt (`cursor`) and the window title (`title`).

# The pane's token tells this shell's marks from those that a program prints.
# It is not exported and not shown by `typeset`. Without one, in a shell that
# Litty did not start, the AI assistant stays off.
# Under `set -x` it is not printed: what is on the screen can go to the assistant.
if (( ${+LITTY_PANE_TOKEN} )); then
  () {
    setopt local_options no_xtrace
    typeset -gH +x _litty_token=$LITTY_PANE_TOKEN
    unset LITTY_PANE_TOKEN
  }
fi
(( ${+_litty_token} )) || typeset -gH +x _litty_token=
[[ -o interactive ]] || return 0
(( ${+_litty_loaded} )) && return 0
typeset -g _litty_loaded=1
typeset -g _litty_running=0

_litty_feats="${LITTY_SHELL_INTEGRATION_FEATURES-}"
_litty_has() { [[ ",${_litty_feats}," == *",$1,"* ]] }

_litty_mark_b=$'%{\e]133;B\a%}'
# Both hide their trace, as it would print the marks themselves.
_litty_marked() {
  { setopt local_options no_xtrace } 2>/dev/null
  [[ $PS1 == *$'\e]133;A'* && $PS1 == *"$_litty_mark_b"* ]]
}
# Adds the prompt start / end marks that a theme dropped when it built PS1.
_litty_mark_prompt() {
  { setopt local_options no_xtrace } 2>/dev/null
  [[ $PS1 == *$'\e]133;A'* ]] || typeset -g PS1=$'%{\e]133;A\a%}'"$PS1"
  [[ $PS1 == *"$_litty_mark_b"* ]] || typeset -g PS1="$PS1$_litty_mark_b"
}
# Sends Litty the message `$1`, with the token and untraced. Elsewhere the token
# is only tested, as `${_litty_token:+x}`, which a trace shows as `x`.
_litty_tell() {
  setopt local_options no_xtrace
  [[ -z $_litty_token ]] || builtin printf '\e]778;%s;%s\a' "$_litty_token" "$1"
}

_litty_precmd() {
  local ret=$?
  if (( _litty_running )); then
    builtin print -n "\e]133;D;${ret}\a"
    typeset -g _litty_running=0
  fi
  if (( ${+_litty_yo_erase} )); then
    builtin print -n "\e[${_litty_yo_erase}A\e[J"
    unset _litty_yo_erase
  fi
  local _litty_pwd="${PWD//[[:cntrl:]]/}"
  # `%` goes first so the later escapes are not encoded again; `;` would split
  # the sequence. A bare `%` after `//` would anchor the pattern at the end.
  _litty_pwd="${_litty_pwd//\%/%25}"
  _litty_pwd="${_litty_pwd// /%20}"
  builtin print -rn -- $'\e]7;file://'"${HOST//[[:cntrl:]]/}${_litty_pwd//\;/%3B}"$'\a'
  if _litty_has title; then
    local _litty_title="${(%):-%~}"
    builtin print -rn -- $'\e]2;'"${_litty_title//[[:cntrl:]]/}"$'\a'
  fi
  _litty_has cursor && builtin print -n "\e[5 q"
  _litty_mark_prompt
  # The user may have set other hooks since: without the start mark the prompt
  # would seem to go on while a command runs.
  local IFS=' '
  if [[ " ${preexec_functions[*]-} " != *" _litty_preexec "* ]]; then
    typeset -ga preexec_functions
    preexec_functions+=(_litty_preexec)
  fi
  # The marks from here until the next command starts (`133;C`) are this shell's.
  _litty_tell prompt
  # The chord that asks for a repaint. Bound here, after the .zshrc, which may
  # pick another main keymap or reset them all.
  local _litty_map
  for _litty_map in emacs viins vicmd; do
    # The user may have deleted a keymap.
    bindkey -M $_litty_map '\e[24;8~' _litty_ai_repaint 2>/dev/null || :
  done
  # Run last, so hooks added later (prompt themes) cannot drop the marks.
  if [[ ${precmd_functions[-1]} != _litty_precmd ]]; then
    typeset -ga precmd_functions=(${precmd_functions:#_litty_precmd} _litty_precmd)
    # At this prompt a hook still runs behind this one, and can drop the marks.
    typeset -g _litty_late=1
  fi
  (( _litty_late )) && _litty_look_later
  return $ret
}

_litty_preexec() {
  _litty_look_no_more
  # Something else than a prompt hook dropped the marks, a widget say. It may do
  # so at each line, and only the hooked widgets mark an entered line again.
  _litty_marked || { typeset -g _litty_late=1; _litty_hook }
  _litty_has cursor && builtin print -n "\e[0 q"
  _litty_has title && builtin print -rn -- $'\e]2;'"${1//[[:cntrl:]]/}"$'\a'
  builtin print -n "\e]133;C\a"
  typeset -g _litty_running=1
}

# Some themes (powerlevel10k) rebuild PS1 in a hook that puts itself behind
# `_litty_precmd` at every prompt. Then the marks are put into the prompt once it
# is drawn, and it is drawn again. The first prompt tells whether that is needed:
# with other themes nothing of this is, and the user's widgets are left alone.
# Once it was needed, each prompt is looked at: marks found later can be those
# that `_litty_pre_redraw` added for a key typed ahead.
# The functions that ZLE calls hide their trace, which would land in the prompt.
typeset -g _litty_late=1 _litty_look_fd= _litty_hooked=

# Calls `_litty_look` when ZLE has drawn the prompt and waits for a key.
_litty_look_later() {
  [[ -o zle ]] || return 0
  _litty_look_no_more
  local fd=-1
  exec {fd}</dev/null || return 0
  typeset -g _litty_look_fd=$fd
  zle -F $fd _litty_look
}
_litty_look_no_more() {
  [[ -n $_litty_look_fd ]] || return 0
  zle -F $_litty_look_fd
  exec {_litty_look_fd}<&-
  typeset -g _litty_look_fd=
}
# Whether `add-zle-hook-widget` exists: zsh has it since 5.3. `autoload` alone
# does not tell, and `+X` fails for one that is loaded already.
_litty_can_hook() {
  local -i known=${+functions[add-zle-hook-widget]}
  autoload +X -Uz add-zle-hook-widget 2>/dev/null || :
  [[ ${functions[add-zle-hook-widget]} == *'builtin autoload -X'* ]] || return 0
  (( known )) || unfunction add-zle-hook-widget
  return 1
}
# Hooks the widgets, once only, as another plugin may wrap the hooks. Not before
# the first prompt, by which the theme has set its own: `_litty_line_finish` has
# to run behind them.
_litty_hook() {
  [[ -z $_litty_hooked ]] || return 0
  typeset -g _litty_hooked=1
  if _litty_can_hook; then
    add-zle-hook-widget zle-line-pre-redraw _litty_pre_redraw
    add-zle-hook-widget zle-line-finish _litty_line_finish
  fi
}
_litty_look() {
  { setopt local_options no_xtrace } 2>/dev/null
  _litty_look_no_more
  if _litty_marked; then
    [[ -n $_litty_hooked ]] || typeset -g _litty_late=0
    return 0
  fi
  _litty_hook
  _litty_mark_prompt
  zle .reset-prompt && zle -R
}
# The theme may build PS1 again while a line is typed, for a late Git status.
_litty_pre_redraw() {
  { setopt local_options no_xtrace } 2>/dev/null
  [[ $CONTEXT == start ]] && (( ! ${+_litty_yo_erase} )) || return 0
  _litty_marked && return 0
  _litty_mark_prompt
  zle .reset-prompt
  return 0
}
# The theme may have drawn another, shorter prompt for the entered line.
_litty_line_finish() {
  { setopt local_options no_xtrace } 2>/dev/null
  [[ $CONTEXT == start ]] || return 0
  if (( ${+_litty_yo_erase} )); then
    # Only ZLE knows how many rows it took: it takes back all but the first.
    PS1= RPS1= zle .reset-prompt
    zle -R
    typeset -g _litty_yo_erase=1
    return 0
  fi
  local at=$CURSOR
  CURSOR=0
  zle -R
  builtin print -n '\e]133;B\a'
  CURSOR=$at
  return 0
}

autoload -Uz add-zsh-hook
add-zsh-hook precmd _litty_precmd
add-zsh-hook preexec _litty_preexec

# `yo` stays in ZLE so natural-language punctuation never becomes shell syntax.
_litty_yo_emit() {
  local payload
  payload=$(builtin printf '%s' "$1" | command base64 | command tr -d '\r\n')
  _litty_tell "yo;$payload"
}
# The trigger word comes from the `ai-trigger` config key; empty means off.
_litty_trigger=${LITTY_AI_TRIGGER-yo}
[[ $_litty_trigger =~ '^[A-Za-z_][A-Za-z0-9_-]*$' ]] || _litty_trigger=
[[ -n ${_litty_token:+x} ]] || _litty_trigger=
if [[ -n $_litty_trigger ]]; then
  eval "$_litty_trigger() { _litty_yo_emit \"\$*\"; }"
fi
# A theme's own descriptor handler (a late Git status) may have drawn the prompt
# without marks after the last key: `_litty_pre_redraw` runs at keys only. Litty
# reads the line from the marks, so it is drawn once more with them.
_litty_mark_line() {
  { setopt local_options no_xtrace } 2>/dev/null
  if _litty_marked; then
    # `_litty_pre_redraw` may just have put them back, and ZLE not drawn yet. It
    # would show them once more at the empty prompt behind a question.
    [[ -z $_litty_hooked ]] || zle -R
    return 0
  fi
  # No command follows a question or an empty line, so `_litty_preexec` does not.
  typeset -g _litty_late=1
  [[ $CONTEXT == start ]] || return 0
  _litty_mark_prompt
  zle .reset-prompt && zle -R
  return 0
}
_litty_accept_line() {
  _litty_mark_line
  # Only the first line of a command can be a question: behind it `yo` is text of
  # a heredoc or a quote, and in `vared` the value of a variable.
  if [[ $CONTEXT == start && -n $_litty_trigger && ( $BUFFER == $_litty_trigger || $BUFFER == ${_litty_trigger}[[:space:]]* ) ]]; then
    local query=${BUFFER#$_litty_trigger}
    query=${query##[[:space:]]#}
    builtin print -s -- "$BUFFER"
    # `zle -I` keeps the typed line on screen but makes accept-line redraw one
    # empty prompt below it. Record that prompt's height so `_litty_precmd` can
    # erase it, and drop its marks so only the real next prompt reports ready.
    local -a rows=("${(@f)${(%)${(e)PS1}}}")
    typeset -g _litty_yo_erase=${#rows}
    zle -I
    BUFFER=''
    _litty_yo_emit "$query"
    typeset -g PS1=${PS1//$'%{\e]133;A\a%}'/}
    typeset -g PS1=${PS1//"$_litty_mark_b"/}
  fi
  zle .accept-line
}
zle -N accept-line _litty_accept_line
_litty_ai_repaint() {
  # What Litty types next is text, not vi commands. `main` is the keymap a new
  # line starts in.
  [[ $KEYMAP == vicmd ]] && zle -K main
  # The answer is over once a prompt with marks is there.
  _litty_marked || _litty_mark_prompt
  zle reset-prompt
}
zle -N _litty_ai_repaint

# Litty may rely on `_litty_mark_line`.
_litty_tell 'init;marks-at-enter'
