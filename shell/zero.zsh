# Zero shell integration for zsh. Zero loads this by itself; to load it by
# hand (for example over ssh), source it from ~/.zshrc.
#
# It tells the terminal where each prompt starts (OSC 133 A), where the
# command you type starts (B), when it begins to run (C) and how it ended
# (D), and which directory the shell is in (OSC 7).
[[ -o interactive ]] || builtin return 0
(( ${+_zero_integrated} )) && builtin return 0
builtin typeset -g _zero_integrated=1

# Powerlevel10k can emit the same marks itself, from its first prompt on.
(( ${+POWERLEVEL9K_TERM_SHELL_INTEGRATION} )) || builtin typeset -g POWERLEVEL9K_TERM_SHELL_INTEGRATION=true

_zero_precmd() {
    builtin local ret=$?
    # Stay last, so a theme that rebuilds the prompt has already done so.
    if [[ ${precmd_functions[-1]} != _zero_precmd ]]; then
        precmd_functions=(${precmd_functions:#_zero_precmd} _zero_precmd)
    fi
    # The terminal ignores this unless a command was running.
    builtin printf '\e]133;D;%s\a' "$ret"
    builtin printf '\e]7;file://%s%s\a' "${HOST-}" "${PWD//\%/%25}"
    builtin printf '\e]1337;RemoteHost=%s@%s\a' "${USER-}" "${HOST-}"
    if [[ $PS1 != *$'\e]133;A'* ]]; then
        PS1=$'%{\e]133;A\a%}'"$PS1"$'%{\e]133;B\a%}'
    fi
}

_zero_preexec() {
    # With the command line, for the command history: `%`, `;`, line breaks
    # and what would end the sequence early are percent-encoded.
    builtin local cmd=${1//\%/%25}
    cmd=${cmd//\;/%3B}
    cmd=${cmd//$'\n'/%0A}
    cmd=${cmd//$'\e'/%1B}
    cmd=${cmd//$'\a'/%07}
    builtin printf '\e]133;C;cmdline_url=%s\a' "$cmd"
}

builtin autoload -Uz add-zsh-hook
add-zsh-hook precmd _zero_precmd
add-zsh-hook preexec _zero_preexec
