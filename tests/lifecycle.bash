set -e
trap 'echo "failed at line $LINENO" >&2' ERR
eval "$(mise activate bash)"
_fixture_shared() { COMPREPLY=(original); }
complete -F _fixture_shared pn
eval "$("$CLI" activate bash)"
cd "$FIXTURE/one"
[[ $(complete -p pn) == 'complete -F __mac_complete pn' && ! -f "$FIXTURE/generations" ]]
# Names map to distinct index variables, and unsafe names are never looked up.
index_vars=' '
for name in a-b a_b a.b a+b a@b a_ub ab 1x; do
    __mac_ixvar "$name"
    [[ $index_vars != *" $__mac_v "* ]]
    index_vars="$index_vars$__mac_v "
done
! __mac_ixvar 'a b'
! __mac_ixvar 'a$(b)'
! __mac_index 'a$(b)'
# Activating again keeps ownership, even when the index comes from an earlier version.
unset $(compgen -v __mac_ix_)
eval "$("$CLI" activate bash)"
__mac_index pn
[[ ${__mac_previous[__mac_i]} == 'complete -F _fixture_shared pn' ]]
[[ $(complete -p pn) == 'complete -F __mac_complete pn' ]]
check() {
    COMP_WORDS=("$1" "") COMP_CWORD=1 COMP_LINE="$1 " COMP_POINT=$((${#1} + 1))
    __mac_complete "$1" '' "$1"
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
# A function or alias that shadows an owned command releases its binding until it goes away.
pnpm() { :; }
__mac_refresh
! complete -p pnpm 2>/dev/null
! __mac_index pnpm
unset -f pnpm
__mac_refresh
[[ $(complete -p pnpm) == 'complete -F __mac_complete pnpm' ]]
alias pnpm=true
__mac_refresh
! complete -p pnpm 2>/dev/null
unalias pnpm
__mac_refresh
[[ $(complete -p pnpm) == 'complete -F __mac_complete pnpm' ]]
export PATH="$FIXTURE/shadow:$PATH"
__mac_refresh
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]]
check pnpm pnpm-two
shadow_path=$PATH
mv "$FIXTURE/shadow/pn" "$FIXTURE/shadow/pnpm"
__mac_refresh
[[ $PATH == "$shadow_path" && $(complete -p pn) == 'complete -F __mac_complete pn' ]] || exit 16
check pn pnpm-two
mv "$FIXTURE/shadow/pnpm" "$FIXTURE/shadow/pn"
__mac_refresh
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]] || exit 17
chmod -x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
[[ $(complete -p pn) == 'complete -F __mac_complete pn' ]] || exit 18
chmod 610 "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
if [[ -x "$FIXTURE/shadow/pn" ]]; then
    [[ $(complete -p pn) == 'complete -F _fixture_shared pn' ]]
else
    [[ $(complete -p pn) == 'complete -F __mac_complete pn' ]]
    check pn pnpm-two
fi
chmod 755 "$FIXTURE/shadow/pn"
mise-auto-completions-refresh
complete -W 'custom' uvx
cd "$FIXTURE/outside"
[[ $(complete -p pn) == 'complete -F _fixture_shared pn' && $(complete -p uvx) == *custom* ]]
! complete -p pnpm 2>/dev/null
# Names with every allowed punctuation character can be offered, found again and released.
mkdir "$FIXTURE/punct"
printf '#!/bin/sh\n' > "$FIXTURE/punct/my-tool_x.y+z@1"
chmod +x "$FIXTURE/punct/my-tool_x.y+z@1"
saved_path=$PATH
PATH="$FIXTURE/punct:$PATH"
__mac_offer my-tool_x.y+z@1 canonical selection
owned_count=${#__mac_owned[@]}
[[ $(complete -p my-tool_x.y+z@1) == 'complete -F __mac_complete my-tool_x.y+z@1' ]]
__mac_index my-tool_x.y+z@1
[[ ${__mac_names[__mac_i]} == canonical && ${__mac_selection[__mac_i]} == selection ]]
__mac_offer my-tool_x.y+z@1 renamed other
[[ ${#__mac_owned[@]} == "$owned_count" && ${__mac_names[__mac_i]} == renamed ]]
__mac_refresh
! complete -p my-tool_x.y+z@1 2>/dev/null
! __mac_index my-tool_x.y+z@1
[[ ${#__mac_owned[@]} == $((owned_count - 1)) ]]
PATH=$saved_path
# A failed plan runs once per key and repeats its error and retry hint only for an explicit refresh.
mkdir "$FIXTURE/stub"
printf '%s\n' '#!/bin/sh' \
    'if test "$2" = ls; then' \
    '    echo ls >> "$FIXTURE/mise-calls"' \
    '    echo "mise: bad config" >&2' \
    '    exit 1' \
    'fi' \
    'exec "$FIXTURE/bin/mise" "$@"' > "$FIXTURE/stub/mise"
chmod +x "$FIXTURE/stub/mise"
plan_runs() { grep -c '^ls$' "$FIXTURE/mise-calls" || :; }
cd "$FIXTURE/one"
__mac_refresh
[[ $(complete -p pnpm) == 'complete -F __mac_complete pnpm' ]]
export PATH="$FIXTURE/stub:$PATH"
__mac_refresh 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
[[ $(plan_runs) == 1 ]] && ! complete -p pnpm 2>/dev/null
__mac_refresh 2> "$FIXTURE/err"
__mac_refresh 2>> "$FIXTURE/err"
[[ $(plan_runs) == 1 && ! -s "$FIXTURE/err" ]]
cd "$FIXTURE/two" 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
__mac_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 2 && ! -s "$FIXTURE/err" ]]
export PATH="$FIXTURE/tools:$PATH"
__mac_refresh 2> "$FIXTURE/err"
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
__mac_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 3 && ! -s "$FIXTURE/err" ]]
rc=0
mise-auto-completions-refresh 2> "$FIXTURE/err" || rc=$?
grep -q 'bad config' "$FIXTURE/err"
grep -q 'Run mise-auto-completions-refresh to retry' "$FIXTURE/err"
[[ $rc != 0 && $(plan_runs) == 4 ]]
__mac_refresh 2> "$FIXTURE/err"
[[ $(plan_runs) == 4 && ! -s "$FIXTURE/err" ]]
# With no default compspec to inspect, the native probe fails before any command substitution.
if ! complete -p -D >/dev/null 2>&1; then
    rc=0
    { set -x; __mac_load_native pnpm || rc=$?; set +x; } 2> "$FIXTURE/trace"
    [[ $rc == 1 ]]
    if grep -q '^++' "$FIXTURE/trace"; then exit 20; fi
fi
