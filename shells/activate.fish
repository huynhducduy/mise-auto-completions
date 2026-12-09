# Keep the vendor's registrations and helper functions inside a child fish.
function __mac_candidates -a name
    set -l id (string escape --style=var -- $name)
    set -l selection __mac_spec_$id
    set -l canonical __mac_name_$id
    set -l line (commandline --current-process --cut-at-cursor | string collect --allow-empty)
    set -l visible (command -s -- "$name")
    set -l tokens (commandline --current-process --tokenize --cut-at-cursor)
    if string match -q '*/*' -- "$tokens[1]"
        set visible "$tokens[1]"
    end
    set -l artifact ("$__mac_bin" script "$name" "$visible" "$$selection" 2>/dev/null)
    if test $status -ne 0
        __mac_queue_notice "$artifact[1]" "$artifact[2]"
        # Run the saved definitions in their original shell so user functions
        # and variables still exist. Leave the stub available for a retry.
        set -l live (complete -c $name)
        complete -ec $name
        __mac_restore_rules "$name" $id
        complete -C "$line"
        complete -ec $name
        for rule in $live
            eval "$rule"
        end
        return
    end
    set -l fish_bin (status fish-path)
    "$fish_bin" --no-config -c '
        test -n "$argv[5]"; and set -lx PATH "$argv[5]" $PATH
        complete -ec "$argv[2]"
        complete -ec "$argv[3]"
        source "$argv[1]"; or return
        if test "$argv[2]" != "$argv[3]"; and not complete -c "$argv[2]" | string length -q
            complete -c "$argv[2]" -w "$argv[3]"
        end
        complete -C "$argv[4]"
    ' -- "$artifact[1]" "$name" "$$canonical" "$line" "$artifact[2]"
end

# An explicit fish erase suppresses its autoloader. Reinstall the stock
# completion lazily so directory changes never execute another tool's script.
function __mac_stock_file -a name
    for dir in $fish_complete_path
        if test -f "$dir/$name.fish"
            printf '%s\n' "$dir/$name.fish"
            return
        end
    end
end

function __mac_source_stock -a name
    set -l stock (__mac_stock_file "$name")
    if test -n "$stock"
        source "$stock"
    else
        status get-file "completions/$name.fish" 2>/dev/null | source
    end
end

function __mac_stock_candidates -a name
    set -l line (commandline --current-process --cut-at-cursor | string collect --allow-empty)
    complete -ec $name
    __mac_source_stock "$name"
    complete -C "$line"
end

function __mac_restore_rules -a name id
    set -l previous __mac_old_$id
    if set -q $previous\[1\]
        for rule in $$previous
            eval "$rule"
        end
        return 0
    end
    set -l stock (__mac_stock_file "$name")
    if test -n "$stock"; or status get-file "completions/$name.fish" >/dev/null 2>&1
        complete -c $name -f -a "(__mac_stock_candidates $name)"
    end
end

function __mac_offer -a name canonical selection
    type -q -- "$name"; and test (type -t -- "$name") = file; or return 0
    set -ga __mac_next $name
    set -l id (string escape --style=var -- $name)
    if not contains -- $name $__mac_owned
        set -l previous (complete -c $name)
        string match -q '*__mise_load_*' -- $previous; and return 0
        set -l stock (__mac_stock_file "$name")
        if test -n "$stock"; and command grep -q 'command mise completion fish --tool' "$stock"
            return 0
        end
        # Erasing an empty registration suppresses fish's deferred autoload.
        if set -q previous[1]
            complete -ec $name
        end
        complete -ec $name
        complete -c $name -f -a "(__mac_candidates $name)"
        set -g __mac_old_$id $previous
        set -ga __mac_owned $name
    end
    set -g __mac_spec_$id "$selection"
    set -g __mac_name_$id "$canonical"
end

function __mac_refresh
    set -l path_state ("$__mac_bin" path-state)
    set -l state_parts (string split -m 1 ' ' -- "$path_state")
    set -l registry_state "$state_parts[2]"
    set -l key (string join \x1f -- "$PWD" (string join : -- $PATH) (string join '' -- $__MISE_SESSION) "$path_state")
    # An invalid registry can only recover after a registry change or a forced refresh.
    if test "$argv[1]" != --force
        if test -n "$registry_state"; and test "$__mac_bad_registry_state" = "$registry_state"
            return 0
        end
        if test -n "$path_state"; and test "$__mac_key" = "$key"
            return 0
        end
        # A failed plan is not retried, and its error not repeated, until the inputs change.
        if test -n "$path_state"; and test "$__mac_failed_key" = "$key"
            return 0
        end
    end
    set -e __mac_bad_registry_state __mac_failed_key
    set -l plan ("$__mac_bin" plan fish)
    set -l plan_status $status
    if test $plan_status -eq 0
        set -g __mac_key "$key"
    else
        set -e __mac_key
        set -g __mac_failed_key "$key"
        set plan
        if test $plan_status -eq 3 # Invalid custom registry
            set -g __mac_bad_registry_state "$registry_state"
        else
            echo 'mise-auto-completions: scan failed; not retrying until the directory, PATH or mise session changes. Run mise-auto-completions-refresh to retry.' >&2
        end
    end
    set -g __mac_next
    for line in $plan
        eval "$line"
    end
    for name in $__mac_owned
        contains -- $name $__mac_next; and continue
        set -l id (string escape --style=var -- $name)
        set -l prev __mac_old_$id
        set -l current (complete -c $name)
        string match -q '*__mise_load_*' -- $current; and continue
        if string match -q "*(__mac_candidates $name)*" -- $current
            set -l extra (string match -v "*(__mac_candidates $name)*" -- $current)
            complete -ec $name
            __mac_restore_rules "$name" $id
            for rule in $extra
                eval "$rule"
            end
        end
        set -e __mac_owned[(contains -i -- $name $__mac_owned)]
        set -e $prev
        set -e __mac_spec_$id
        set -e __mac_name_$id
    end
    if test "$argv[1]" = --force
        return $plan_status
    end
end

function mise-auto-completions-refresh
    __mac_refresh --force
end

function __mac_queue_notice -a header message
    status is-interactive; and string match -q 'notice *' -- "$header"; or return 0
    set -l key (string replace 'notice ' '' -- "$header")
    contains -- "$key" $__mac_notified; and return 0
    set -ga __mac_notified "$key"
    set -ga __mac_pending_notices "$message"
end

function __mac_cd --on-variable PWD
    __mac_refresh
end
function __mac_prompt --on-event fish_prompt
    __mac_refresh
    if set -q __mac_pending_notices[1]
        printf '%s\n' $__mac_pending_notices >&2
        set -e __mac_pending_notices
    end
end
__mac_refresh --force
