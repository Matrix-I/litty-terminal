# Litty shell integration for bash. Litty starts `bash --rcfile <this file>`
# (works on every bash, including macOS's 3.2), so load the login startup files
# as the login shell Litty would otherwise start, then install the hooks.
#
# The user may have `set -u` on, where reading an unset variable ends a script or
# a hook. A variable that this file does not set is read as `${name-}`.

# The pane's token tells this shell's marks from those that a program prints.
# Taken out of the environment before any program can start, and not exported.
# Without one, in a shell that Litty did not start, the AI assistant stays off.
# Under `set -x` it is not printed: what is on the screen can go to the assistant.
_litty_flags=$-
{ set +x; } 2>/dev/null
_litty_token=${LITTY_PANE_TOKEN-${_litty_token-}}
builtin unset LITTY_PANE_TOKEN
[[ $_litty_flags != *x* ]] || set -x
builtin unset _litty_flags

# Sends Litty the message `$1`, with the token and untraced. Elsewhere the token
# is only tested, as `${_litty_token:+x}`, which a trace shows as `x`.
_litty_tell() {
  local flags=$-
  { set +x; } 2>/dev/null
  [[ -z $_litty_token ]] || builtin printf '\e]778;%s;%s\a' "$_litty_token" "$1"
  [[ $flags != *x* ]] || set -x
}

if [ -n "${LITTY_BASH_INJECT-}" ]; then
  builtin unset LITTY_BASH_INJECT
  if [ -r /etc/profile ]; then builtin source /etc/profile; fi
  for _litty_f in "${HOME-}/.bash_profile" "${HOME-}/.bash_login" "${HOME-}/.profile"; do
    if [ -r "$_litty_f" ]; then
      builtin source "$_litty_f"
      break
    fi
  done
  builtin unset _litty_f
fi

# OSC 133 prompt / command marks, OSC 7 working directory and, per
# LITTY_SHELL_INTEGRATION_FEATURES, a bar cursor and the window title.
[[ $- == *i* ]] || return 0
[[ -n ${_litty_loaded-} ]] && return 0
_litty_loaded=1

_litty_feats="${LITTY_SHELL_INTEGRATION_FEATURES-}"
_litty_has() { [[ ",${_litty_feats}," == *",$1,"* ]]; }

# Title sequence for the command being run, set when Enter accepts a line
# (bash 4+) and printed by PS0; cleared at every prompt.
_litty_cmd_title=
# Record an accepted line (several for a multi-line command) as the title.
_litty_record_title() {
  [[ -n ${1//[[:space:]]/} ]] || return 0
  local line="${1//[[:cntrl:]]/ }"
  # Drop the leading space an ignorespace line starts with.
  line="${line#"${line%%[![:space:]]*}"}"
  local prev="${_litty_cmd_title#$'\e]2;'}"
  prev="${prev%$'\a'}"
  builtin printf -v _litty_cmd_title '\e]2;%s\a' "${prev:+$prev }$line"
}

_litty_yo_redraw=
_litty_yo_query=
# No line was entered since the prompt. The next one continues a command, in a
# heredoc or a quote, or goes to `read -e`: it is no question.
_litty_first_line=
# Litty's part of PS0, for Bash from 4.4 on.
_litty_ps0=
# What has to stay the last hook, for Bash before 4.4.
_litty_arm_last=
# Whether the DEBUG trap called Litty's function, not another one that does.
_litty_own_trap=

_litty_prompt_command() {
  local ret=$?
  _litty_armed=
  _litty_cmd_title=
  _litty_first_line=1
  local _litty_yo_pending=$_litty_yo_redraw
  _litty_yo_redraw=
  printf '\e]133;D;%s\a' "$ret"
  local _litty_pwd="${PWD-}" _litty_host="${HOSTNAME-}"
  _litty_pwd="${_litty_pwd//[[:cntrl:]]/}"
  # `%` goes first so the later escapes are not encoded again; `;` would split
  # the sequence. The title below keeps the plain path.
  local _litty_url="${_litty_pwd//\%/%25}"
  _litty_url="${_litty_url// /%20}"
  printf '\e]7;file://%s%s\a' "${_litty_host//[[:cntrl:]]/}" "${_litty_url//\;/%3B}"
  _litty_has title && printf '\e]2;%s\a' "${_litty_pwd/#${HOME-}/\~}"
  _litty_has cursor && printf '\e[5 q'
  _litty_unmark_prompt
  if [[ -n $_litty_own_trap && ${PROMPT_COMMAND-} != *"$_litty_arm_last" ]]; then
    # A hook added behind it would count as the user's first command. Not where
    # a tool has the DEBUG trap: its own last hook may have to stay the last.
    PROMPT_COMMAND="${PROMPT_COMMAND//"$_litty_arm_last"/:}"$'\n'"$_litty_arm_last"
  fi
  _litty_own_trap=
  if [[ -n $_litty_yo_pending ]]; then
    # Emit the query only now, after the prompt Readline redrew for the
    # abandoned `yo` line is erased, so the next prompt-ready mark is the real one.
    builtin printf '\e[1A\e[J'
    _litty_yo_emit "$_litty_yo_query"
  fi
  return $ret
}

# Prompt start / end marks. They go around PS1 after the user's prompt hooks,
# which may build it anew, and come off before those run: a hook that looks at
# PS1 finds it as it left it, and does not add its part a second time.
_litty_mark_a='\[\e]133;A\a\]'
_litty_mark_b='\[\e]133;B\a\]'
_litty_unmark_prompt() {
  PS1="${PS1-}"
  PS1="${PS1//"$_litty_mark_a"/}"
  PS1="${PS1//"$_litty_mark_b"/}"
}
_litty_prompt_marks() {
  local ret=$?
  _litty_unmark_prompt
  PS1="$_litty_mark_a$PS1$_litty_mark_b"
  # The user may have set another PS0 since: without the mark the prompt would
  # seem to go on while a command runs.
  if [[ -n $_litty_ps0 && ${PS0-} != *"$_litty_ps0"* ]]; then PS0="$_litty_ps0${PS0-}"; fi
  # A program can leave bracketed paste on. Readline turns it on again for its
  # prompt where it knows it; to Bash 3.2 the marks of a paste would be keys.
  builtin printf '\e[?2004l'
  # The marks from here until the next command starts (`133;C`) are this shell's.
  _litty_tell prompt
  return $ret
}

# An exported `PROMPT_COMMAND` reaches a Bash started from here, which has none of
# Litty's functions: there its entries have to be empty. The mark of this shell is
# an array, which neither `export` nor `set -a` passes on.
_litty_here=('')
# The first entry keeps the status for the user's hooks there too. `&& :` keeps
# `set -e` and an ERR trap away from it, and leaves every status as it is.
_litty_first_entry='${_litty_here[0]+_litty_prompt_command}${_litty_here[0]-$(exit $?)} && :'
# No hook of the user's comes behind the last entry, and Bash restores `$?`. The
# marks return the status they found: `&& :` keeps it from `set -e` and an ERR
# trap here too.
_litty_marks_entry='${_litty_here[0]+_litty_prompt_marks} && :'
_litty_arm_entry='${_litty_here[0]+_litty_arm}'

# Puts Litty's functions before and after the user's prompt hooks; `$1` is the
# entry that comes last. Bash runs all of an array from 5.1 on, before that its
# first entry, which is also what the plain variable names. In a string each part
# gets a line of its own: a `;` after a hook that ends in one is a syntax error.
_litty_wrap_prompt_command() {
  local nl=$'\n'
  if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )) \
    && [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
    PROMPT_COMMAND=("$_litty_first_entry" "${PROMPT_COMMAND[@]}" "$1")
  else
    PROMPT_COMMAND="$_litty_first_entry$nl${PROMPT_COMMAND-}$nl$1"
  fi
}

# PS0 (bash 4.4+) runs after a command is read, before it executes.
if (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
  _litty_ps0='\[\e]133;C\a\]'
  if _litty_has cursor; then _litty_ps0='\[\e[0 q\e]133;C\a\]'; fi
  if _litty_has title; then _litty_ps0+='${_litty_cmd_title-}'; fi
  PS0="$_litty_ps0${PS0-}"
  _litty_wrap_prompt_command "$_litty_marks_entry"
elif [[ -z "$(trap -p DEBUG)" ]]; then
  # Older bash (macOS /bin/bash 3.2) has no PS0: a DEBUG trap armed at the end
  # of PROMPT_COMMAND marks the first command the user runs. Skipped when
  # something else (bash-preexec, ...) already owns the trap.
  _litty_armed=
  # No READLINE_LINE or PS0: title from the newest history entry, skipped
  # when its number did not advance (the command was not recorded).
  _litty_histno=
  _litty_history_number() {
    local n="${1#"${1%%[![:space:]]*}"}"
    builtin printf '%s' "${n%%[!0-9]*}"
  }
  _litty_arm() {
    # `|| :` for `set -e` and an ERR trap. Not `&& :` on the arm entry: that `:`
    # would fire the armed DEBUG trap, and count as the user's command.
    _litty_prompt_marks || :
    _litty_armed=1
    # `if`, not `&&`: this is the last PROMPT_COMMAND entry and must leave $? at 0.
    if _litty_has title; then
      _litty_histno=$(_litty_history_number "$(HISTTIMEFORMAT= builtin history 1)")
    fi
  }
  _litty_history_title() {
    local cmd
    cmd=$(HISTTIMEFORMAT= builtin history 1)
    [[ $(_litty_history_number "$cmd") != "$_litty_histno" ]] || return 0
    cmd="${cmd#"${cmd%%[![:space:]]*}"}"
    cmd="${cmd#*[0-9][* ] }"
    cmd="${cmd#"${cmd%%[![:space:]]*}"}"
    builtin printf '\e]2;%s\a' "${cmd//[[:cntrl:]]/}"
  }
  # Whether the command is a hook behind Litty's last one, or runs in one or in a
  # function of Litty's: under `set -T` or `extdebug` the trap fires there too.
  _litty_in_hook() {
    local IFS=' ' word hooks="${PROMPT_COMMAND-}" outer="${FUNCNAME[${#FUNCNAME[@]}-1]}"
    [[ " ${FUNCNAME[*]:2}" != *" _litty_"* ]] || return 0
    hooks=" ${hooks##*"$_litty_arm_last"} "
    for word in "$BASH_COMMAND" "$outer"; do
      [[ $hooks != *[!A-Za-z0-9_./-]"$word"[!A-Za-z0-9_./-]* ]] || return 0
    done
    return 1
  }
  _litty_debug() {
    if [[ $BASH_COMMAND == *+_litty_prompt_command\}* ]]; then
      [[ -n ${FUNCNAME[1]-} ]] || _litty_own_trap=1
      return 0
    fi
    # Nor the repaint chord's function, which the user did not run, nor what the
    # prompt itself runs.
    [[ -n $_litty_armed && $BASH_COMMAND != _litty_ai_repaint && $BASH_SUBSHELL == 0 ]] || return 0
    ! _litty_in_hook || return 0
    _litty_armed=
    _litty_has cursor && printf '\e[0 q'
    printf '\e]133;C\a'
    # A non-zero DEBUG trap status skips the command under `shopt -s extdebug`.
    if _litty_has title; then _litty_history_title; fi
  }
  _litty_arm_last=$_litty_arm_entry
  _litty_wrap_prompt_command "$_litty_arm_last"
  trap '_litty_debug' DEBUG
else
  _litty_wrap_prompt_command "$_litty_marks_entry"
  # Nothing tells Litty when a command starts, so it could take what a program
  # prints for the input at the prompt: no AI assistant here.
  _litty_token=
fi

_litty_yo_emit() {
  local payload
  payload=$(builtin printf '%s' "$1" | command base64 | command tr -d '\r\n')
  _litty_tell "yo;$payload"
}
# The trigger word comes from the `ai-trigger` config key; empty means off.
_litty_trigger=${LITTY_AI_TRIGGER-yo}
[[ $_litty_trigger =~ ^[A-Za-z_][A-Za-z0-9_-]*$ ]] || _litty_trigger=
[[ -n ${_litty_token:+x} ]] || _litty_trigger=
# Before Bash 4 Litty takes the line over before it is entered. One that gets
# here was entered where Litty did not know that the shell was at its prompt.
_litty_yo_not_taken() {
  builtin printf '%s: Litty did not take this question. Press Ctrl+C, then ask again.\n' "$_litty_trigger" >&2
  return 1
}
if [[ -z $_litty_trigger ]]; then
  :
elif (( BASH_VERSINFO[0] >= 4 )); then
  eval "$_litty_trigger() { _litty_yo_emit \"\$*\"; }"
else
  eval "$_litty_trigger() { _litty_yo_not_taken; }"
fi
_litty_yo_accept() {
  local first=$_litty_first_line
  _litty_first_line=
  if [[ -z $_litty_trigger || -z $first ]]; then
    _litty_has title && _litty_record_title "$READLINE_LINE"
    return 0
  fi
  case $READLINE_LINE in
    "$_litty_trigger"|"$_litty_trigger"[[:space:]]*)
      local original="$READLINE_LINE" query="${READLINE_LINE#"$_litty_trigger"}"
      history -s -- "$original"
      builtin printf '\r\n%s\r\n' "$original"
      READLINE_LINE=''
      READLINE_POINT=0
      # Readline redraws the prompt (marks included) before the bound \C-j
      # accepts the empty line; defer the query to the next prompt command.
      _litty_yo_redraw=1
      _litty_yo_query=$query
      ;;
    *)
      if _litty_has title; then _litty_record_title "$READLINE_LINE"; fi
      ;;
  esac
}
# READLINE_LINE exists only in Bash 4+. Older Bash delegates interception to
# Litty before Enter reaches Readline, keeping punctuation out of shell syntax.
_litty_ai_repaint() { :; }
# Bound in every keymap: the user may turn on vi mode at any time. The repaint
# chord goes through a macro because `bind -x` takes only two keys before 4.3.
for _litty_map in emacs-standard vi-insert vi-command; do
  if (( BASH_VERSINFO[0] >= 4 )); then
    bind -m $_litty_map -x '"\C-x\C-y":_litty_yo_accept'
    bind -m $_litty_map '"\C-m":"\C-x\C-y\C-j"'
  fi
done
for _litty_map in emacs-standard vi-insert; do
  bind -m $_litty_map -x '"\C-x\C-z":_litty_ai_repaint'
  bind -m $_litty_map '"\e[24;8~":"\C-x\C-z"'
done
builtin unset _litty_map
# From vi command mode `i` comes first: what Litty types next is then text.
bind -m vi-command '"\e[24;8~":"i\C-x\C-z"'
if [[ -z $_litty_arm_last ]]; then
  _litty_tell init
# The DEBUG trap misses commands, a subshell for one, and the user may replace
# it: Litty takes the prompt to have ended when a line is entered.
elif (( BASH_VERSINFO[0] >= 4 )); then
  _litty_tell 'init;enter-ends-prompt'
else
  _litty_tell 'init;direct;enter-ends-prompt'
fi
