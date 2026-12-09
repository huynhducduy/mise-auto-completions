set -e
trap 'echo "failed at line $LINENO" >&2' ERR
eval "$(mise activate bash)"
_fixture_shared() { COMPREPLY=(original); }
complete -F _fixture_shared pn
eval "$("$CLI" activate bash)"
cd "$FIXTURE/one"
[[ $(complete -p pn) == 'complete -F __mise_auto_completions_complete pn' && ! -f "$FIXTURE/generations" ]]
check() {
    COMP_WORDS=("$1" "") COMP_CWORD=1 COMP_LINE="$1 " COMP_POINT=$((${#1} + 1))
    __mise_auto_completions_complete "$1" '' "$1"
    [[ ${COMPREPLY[0]} == "$2" ]]
    _fixture_shared
    [[ ${COMPREPLY[0]} == original ]]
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
echo "complete -W static-edited hyperfine" > "$FIXTURE/tools/hyperfine/2.0.0/hyperfine.bash"
check hyperfine static-edited
export PATH="$FIXTURE/shadow:$PATH"
__mise_auto_completions_refresh
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]]
check pnpm pnpm-two
shadow_path=$PATH
mv "$FIXTURE/shadow/pn" "$FIXTURE/shadow/pnpm"
__mise_auto_completions_refresh
[[ $PATH == "$shadow_path" && $(complete -p pn) == 'complete -F __mise_auto_completions_complete pn' ]] || exit 16
check pn pnpm-two
mv "$FIXTURE/shadow/pnpm" "$FIXTURE/shadow/pn"
__mise_auto_completions_refresh
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]] || exit 17
chmod -x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
[[ $(complete -p pn) == 'complete -F __mise_auto_completions_complete pn' ]] || exit 18
chmod 610 "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
if [[ -x "$FIXTURE/shadow/pn" ]]; then
    [[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]]
else
    [[ $(complete -p pn) == 'complete -F __mise_auto_completions_complete pn' ]]
    check pn pnpm-two
fi
chmod 755 "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
complete -W 'custom' uvx
cd "$FIXTURE/outside"
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' && $(complete -p uvx) == *custom* ]]
! complete -p pnpm 2>/dev/null
