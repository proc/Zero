# Zero shell integration for bash. Add this line to ~/.bashrc:
#
#   [ -n "$ZERO_SHELL_INTEGRATION" ] && source "$ZERO_SHELL_INTEGRATION/zero.bash"
#
# It tells the terminal where each prompt starts (OSC 133 A), where the
# command you type starts (B), when it begins to run (C) and how it ended
# (D), and which directory the shell is in (OSC 7).
[[ $- == *i* ]] || return 0
[[ -z "${_zero_integrated-}" ]] || return 0
_zero_integrated=1
_zero_at_prompt=""

# Runs first in PROMPT_COMMAND, to see the command's own exit status.
_zero_status() {
    _zero_ret=$?
    _zero_at_prompt=""
    return "$_zero_ret"
}

# Runs last in PROMPT_COMMAND, after anything that rebuilds the prompt.
_zero_prompt() {
    # The terminal ignores this unless a command was running.
    printf '\e]133;D;%s\a' "${_zero_ret-0}"
    printf '\e]7;file://%s%s\a' "${HOSTNAME-}" "${PWD//%/%25}"
    printf '\e]1337;RemoteHost=%s@%s\a' "${USER-}" "${HOSTNAME-}"
    if [[ $PS1 != *'133;A'* ]]; then
        # bash redraws only the last line of its prompt when the window is
        # resized, which redraw=0 tells the terminal.
        PS1='\[\e]133;A;redraw=0\a\]'"$PS1"'\[\e]133;B\a\]'
    fi
    _zero_at_prompt=1
}

if [[ -n "${BASH_VERSINFO-}" ]] && (( BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4) )); then
    # bash 4.4 and later print PS0 just before running a command.
    PS0='\e]133;C\a'"${PS0-}"
else
    # Older bash (macOS ships 3.2): the DEBUG trap runs before every simple
    # command; the first one after a prompt is the command line starting.
    _zero_preexec() {
        [[ -n "$_zero_at_prompt" ]] || return 0
        [[ -z "${COMP_LINE-}" ]] || return 0
        _zero_at_prompt=""
        printf '\e]133;C\a'
    }
    trap '_zero_preexec' DEBUG
fi

PROMPT_COMMAND="_zero_status${PROMPT_COMMAND:+; $PROMPT_COMMAND}; _zero_prompt"
