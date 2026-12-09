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
cd "$FIXTURE/two"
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
