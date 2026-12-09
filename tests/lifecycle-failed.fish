# A failed plan runs once per key, and its error and retry hint appear once per run.
# The parent redirects this process's stderr to $FIXTURE/err, which the steps below read.
set -g err "$FIXTURE/err"
set -g calls "$FIXTURE/mise-calls"
mkdir "$FIXTURE/stub"
printf '%s\n' '#!/bin/sh' \
    'if test "$2" = ls; then' \
    '    echo ls >> "$FIXTURE/mise-calls"' \
    '    echo "mise: bad config" >&2' \
    '    exit 1' \
    'fi' \
    'exec "$FIXTURE/bin/mise" "$@"' > "$FIXTURE/stub/mise"
chmod +x "$FIXTURE/stub/mise"
true > "$calls"
function plan_runs
    grep -c '^ls$' "$calls"; or true
end
function logged -a pattern
    grep -c -- "$pattern" "$err"; or true
end
function check_failures -a runs
    test "$runs" -ge 1; and test (logged 'bad config') -eq $runs; and test (logged 'Run mise-auto-completions-refresh to retry') -eq $runs
end
# Prompts after a change settle on one key. A later prompt must then run nothing and print nothing.
function settle_then_idle
    emit fish_prompt
    emit fish_prompt
    set -l runs (plan_runs)
    true > "$err"
    emit fish_prompt
    emit fish_prompt
    test (plan_runs) -eq $runs; and test ! -s "$err"
end
function planned
    string match -q '*__mise_auto_completions_candidates*' -- (complete -c pnpm)
end
mise activate fish | source
"$CLI" activate fish | source
cd "$FIXTURE/one"
emit fish_prompt
planned; or exit 21
set -gx PATH "$FIXTURE/stub" $PATH
true > "$err"
emit fish_prompt
set -l runs (plan_runs)
check_failures $runs; or exit 22
planned; and exit 23
true > "$err"
settle_then_idle; or exit 24
set -l before (plan_runs)
true > "$err"
cd "$FIXTURE/two"
emit fish_prompt
emit fish_prompt
set -l runs (math (plan_runs) - $before)
check_failures $runs; or exit 25
true > "$err"
settle_then_idle; or exit 26
set -l before (plan_runs)
set -gx PATH "$FIXTURE/tools" $PATH
true > "$err"
emit fish_prompt
emit fish_prompt
set -l runs (math (plan_runs) - $before)
check_failures $runs; or exit 27
true > "$err"
settle_then_idle; or exit 28
set -l before (plan_runs)
true > "$err"
mise-auto-completions-refresh
test $status -ne 0; or exit 29
check_failures 1; or exit 30
test (math (plan_runs) - $before) -eq 1; or exit 31
true > "$err"
settle_then_idle; or exit 32
# Once the failure goes away, the next change registers the completions again.
set -gx PATH (string match -v -- "$FIXTURE/stub" $PATH)
emit fish_prompt
emit fish_prompt
planned; or exit 33
