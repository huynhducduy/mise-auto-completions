mise activate fish | source
mkdir -p "$FIXTURE/stock"
echo 'complete -c uv -fa stock-uv' > "$FIXTURE/stock/uv.fish"
set -p fish_complete_path "$FIXTURE/stock"
complete -c pn -fa original
"$CLI" activate fish | source
cd "$FIXTURE/one"
test ! -e "$FIXTURE/generations"; or exit 10
function check -a name expected
    set -l replies (complete -C "$name " | string replace -r '\t.*' '')
    if not contains -- $expected $replies
        echo "missing '$expected' for '$name' in: $replies" >&2
        exit 1
    end
end
touch "$FIXTURE/fail"
check pn original
rm "$FIXTURE/fail"
check pn pnpm-one
check pnpm pnpm-one
check uvx uvx-one
check hyperfine static-one
test (wc -l < "$FIXTURE/generations") -eq 2; or exit 11
cd "$FIXTURE/two"
check pn pnpm-two
check uvx uvx-two
check hyperfine static-two
echo "complete -c hyperfine -fa static-edited" > "$FIXTURE/tools/hyperfine/2.0.0/hyperfine.fish"
check hyperfine static-edited
set -gx PATH "$FIXTURE/shadow" $PATH
emit fish_prompt
check pn original
check pnpm pnpm-two
set -l shadow_path (string join : -- $PATH)
mv "$FIXTURE/shadow/pn" "$FIXTURE/shadow/pnpm"
emit fish_prompt
test (string join : -- $PATH) = "$shadow_path"; or exit 16
check pn pnpm-two
mv "$FIXTURE/shadow/pnpm" "$FIXTURE/shadow/pn"
emit fish_prompt
check pn original
chmod -x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh; or exit 17
check pn pnpm-two
chmod +x "$FIXTURE/shadow/pn"
mise-auto-completions-refresh; or exit 18
complete -ec uvx
complete -c uvx -fa custom
cd "$FIXTURE/outside"
emit fish_prompt
check pn original
check uvx custom
string match -q '*__mise_auto_completions_candidates*' -- (complete -c pnpm); and exit 15
mkdir "$FIXTURE/system"
ln -s /bin/echo "$FIXTURE/system/uv"
set -gx PATH "$FIXTURE/system" $PATH
emit fish_prompt
check uv stock-uv
# Fish event handlers write to the shell's own stderr, so run the failed-plan checks in a child
# fish whose whole stderr, handlers and the helper included, goes to a log file.
set -l fish_bin (status fish-path)
env PATH="$FIXTURE/bin:/usr/bin:/bin:/usr/sbin:/sbin" "$fish_bin" --no-config (status dirname)/lifecycle-failed.fish 2>>"$FIXTURE/err"
or begin
    set -l code $status
    cat "$FIXTURE/err" >&2
    exit $code
end
