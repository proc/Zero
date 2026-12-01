# Zero shell integration: loaded in place of your own .zshenv, which it then
# sources. Zero points ZDOTDIR here when it starts zsh; the first thing this
# file does is put ZDOTDIR back, so every other startup file is read from the
# usual place.
if [[ -n "${ZERO_ORIG_ZDOTDIR+X}" ]]; then
    builtin export ZDOTDIR="$ZERO_ORIG_ZDOTDIR"
    builtin unset ZERO_ORIG_ZDOTDIR
else
    builtin unset ZDOTDIR
fi
{
    builtin typeset _zero_file="${ZDOTDIR-$HOME}/.zshenv"
    [[ ! -r "$_zero_file" ]] || builtin source -- "$_zero_file"
} always {
    if [[ -o interactive && -r "${ZERO_SHELL_INTEGRATION-}/zero.zsh" ]]; then
        builtin source -- "$ZERO_SHELL_INTEGRATION/zero.zsh"
    fi
    builtin unset _zero_file
}
