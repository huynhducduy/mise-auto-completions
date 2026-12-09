setopt err_exit
trap 'print -u2 -- "failed at line $LINENO"' ZERR
autoload -Uz compinit
compinit -u -D
eval "$(mise activate zsh)"
_fixture_shared() { print -r -- original; }
compdef _fixture_shared pn
before=$FPATH
eval "$("$CLI" activate zsh)"
cd "$FIXTURE/one"
[[ ${_comps[pn]} == '__mise_auto_completions_complete pn' && ! -f "$FIXTURE/generations" ]]
check() {
    local -a words=( "$1" )
    eval "${_comps[$1]}" > "$FIXTURE/result"
    [[ $(<"$FIXTURE/result") == "$2" && $(_fixture_shared) == original ]]
}
touch "$FIXTURE/fail"
check pn original
rm "$FIXTURE/fail"
check pn pnpm-one
check pnpm pnpm-one
check uvx uvx-one
check hyperfine static-one
[[ $(wc -l < "$FIXTURE/generations") -eq 2 ]]
# While a command line runs, the precmd that follows handles directory changes.
__mise_auto_completions_preexec
[[ $__mise_auto_completions_line_running == 0 ]]  # Only an interactive shell reads command lines.
__mise_auto_completions_line_running=1
cd "$FIXTURE/two"
[[ ${__mise_auto_completions_selection[pnpm]} == *'"version":"1.0.0"'* ]]
__mise_auto_completions_refresh
[[ $__mise_auto_completions_line_running == 0 && ${__mise_auto_completions_selection[pnpm]} == *'"version":"2.0.0"'* ]]
# Nothing would clear the flag without our precmd hook, so chpwd must refresh at once.
saved_precmd=( "${precmd_functions[@]}" )
[[ -n ${(M)saved_precmd:#__mise_auto_completions_refresh} ]]
precmd_functions=()
__mise_auto_completions_line_running=1
cd "$FIXTURE/one"
[[ $__mise_auto_completions_line_running == 0 && ${__mise_auto_completions_selection[pnpm]} == *'"version":"1.0.0"'* ]]
__mise_auto_completions_line_running=1
cd "$FIXTURE/two"
[[ $__mise_auto_completions_line_running == 0 && ${__mise_auto_completions_selection[pnpm]} == *'"version":"2.0.0"'* ]]
unset precmd_functions
__mise_auto_completions_line_running=1
cd "$FIXTURE/one"
[[ ${__mise_auto_completions_selection[pnpm]} == *'"version":"1.0.0"'* ]]
precmd_functions=( "${saved_precmd[@]}" )
add-zsh-hook -d precmd __mise_auto_completions_refresh
__mise_auto_completions_line_running=1
cd "$FIXTURE/two"
[[ ${__mise_auto_completions_selection[pnpm]} == *'"version":"2.0.0"'* ]]
# A hook registered again with add-zsh-hook defers once more.
add-zsh-hook precmd __mise_auto_completions_refresh
[[ ${#${(M)precmd_functions:#__mise_auto_completions_refresh}} == 1 ]]
__mise_auto_completions_line_running=1
cd "$FIXTURE/one"
[[ ${__mise_auto_completions_selection[pnpm]} == *'"version":"2.0.0"'* ]]
__mise_auto_completions_refresh
[[ $__mise_auto_completions_line_running == 0 && ${__mise_auto_completions_selection[pnpm]} == *'"version":"1.0.0"'* ]]
cd "$FIXTURE/two"
[[ ${__mise_auto_completions_selection[pnpm]} == *'"version":"2.0.0"'* ]]
check pn pnpm-two
check uvx uvx-two
check hyperfine static-two
print -r -- 'print -r -- static-edited' > "$FIXTURE/tools/hyperfine/2.0.0/_hyperfine"
check hyperfine static-edited
export PATH="$FIXTURE/shadow:$PATH"
__mise_auto_completions_refresh
[[ ${_comps[pn]} == _fixture_shared ]]
check pnpm pnpm-two
shadow_path=$PATH
mv "$FIXTURE/shadow/pn" "$FIXTURE/shadow/pnpm"
__mise_auto_completions_refresh
[[ $PATH == "$shadow_path" && ${_comps[pn]} == '__mise_auto_completions_complete pn' ]]
check pn pnpm-two
mv "$FIXTURE/shadow/pnpm" "$FIXTURE/shadow/pn"
__mise_auto_completions_refresh
[[ ${_comps[pn]} == _fixture_shared ]]
chmod -x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
check pn pnpm-two
chmod +x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
compdef custom_completion uvx
cd "$FIXTURE/outside"
[[ ${_comps[pn]} == _fixture_shared && ${_comps[uvx]} == custom_completion && ${_comps[pnpm]-} != '__mise_auto_completions_complete pnpm' ]]
[[ $FPATH == "$before" ]]
# A failed plan runs once per key and repeats its error and retry hint only for an explicit refresh.
mkdir "$FIXTURE/stub"
print -r -- '#!/bin/sh
if test "$2" = ls; then
    echo ls >> "$FIXTURE/mise-calls"
    echo "mise: bad config" >&2
    exit 1
fi
exec "$FIXTURE/bin/mise" "$@"' > "$FIXTURE/stub/mise"
chmod +x "$FIXTURE/stub/mise"
plan_runs() { grep -c '^ls$' "$FIXTURE/mise-calls" || :; }
cd "$FIXTURE/one"
__mise_auto_completions_refresh
[[ ${_comps[pnpm]} == '__mise_auto_completions_complete pnpm' ]]
export PATH="$FIXTURE/stub:$PATH"
__mise_auto_completions_refresh 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
[[ $(plan_runs) == 1 && ${_comps[pnpm]-} != '__mise_auto_completions_complete pnpm' ]]
__mise_auto_completions_refresh 2> "$FIXTURE/err"
__mise_auto_completions_refresh 2>> "$FIXTURE/err"
[[ $(plan_runs) == 1 && ! -s "$FIXTURE/err" ]]
cd "$FIXTURE/two" 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
__mise_auto_completions_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 2 && ! -s "$FIXTURE/err" ]]
export PATH="$FIXTURE/tools:$PATH"
__mise_auto_completions_refresh 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
__mise_auto_completions_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 3 && ! -s "$FIXTURE/err" ]]
rc=0
mise-auto-completions-refresh 2> "$FIXTURE/err" || rc=$?
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
[[ $rc != 0 && $(plan_runs) == 4 ]]
__mise_auto_completions_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 4 && ! -s "$FIXTURE/err" ]]
