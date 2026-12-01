# Zero shell integration for fish. Add this line to ~/.config/fish/config.fish:
#
#   test -n "$ZERO_SHELL_INTEGRATION"; and source "$ZERO_SHELL_INTEGRATION/zero.fish"
#
# It tells the terminal where each prompt starts (OSC 133 A), when a command
# begins to run (C) and how it ended (D), and which directory the shell is in
# (OSC 7).
status is-interactive; or return 0
set -q _zero_integrated; and return 0
set -g _zero_integrated 1

function _zero_prompt --on-event fish_prompt
    set -l ret $status
    # The terminal ignores this unless a command was running.
    printf '\e]133;D;%s\a' $ret
    printf '\e]7;file://%s%s\a' (hostname) (string escape --style=url -- $PWD)
    printf '\e]1337;RemoteHost=%s@%s\a' $USER (hostname)
    printf '\e]133;A\a'
end

function _zero_preexec --on-event fish_preexec
    # With the command line, for the command history.
    printf '\e]133;C;cmdline_url=%s\a' (string escape --style=url -- "$argv[1]")
end
