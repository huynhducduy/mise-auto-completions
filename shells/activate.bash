# Indexed arrays keep this hook usable with macOS's Bash 3.2, which has no
# associative arrays. Each owned name maps to its array index through a variable
# whose name encodes the command name. Command names only contain letters,
# digits and _-.+@, so replacing each other character with an underscore and a
# letter is reversible. Set __mac_v to the variable name, or fail for other names.
__mac_ixvar() {
    __mac_v=$1
    if [[ $__mac_v == *[!a-zA-Z0-9]* ]]; then
        [[ $__mac_v == *[!a-zA-Z0-9_.+@-]* ]] && return 1
        __mac_v=${__mac_v//_/_u}
        __mac_v=${__mac_v//-/_d}
        __mac_v=${__mac_v//./_p}
        __mac_v=${__mac_v//+/_a}
        __mac_v=${__mac_v//@/_t}
    fi
    __mac_v=__mac_ix_$__mac_v
}

# Set the caller's __mac_i to the index of owned name $1.
__mac_index() {
    local __mac_v
    __mac_ixvar "$1" || return 1
    __mac_i=${!__mac_v-}
    [[ -n $__mac_i && ${__mac_owned[__mac_i]-} == "$1" ]]
}

# Record that owned name $1 lives at index $2, or forget it when $2 is empty.
__mac_index_set() {
    local __mac_v
    __mac_ixvar "$1" || return 0
    if [[ -n ${2-} ]]; then
        printf -v "$__mac_v" %s "$2"
    else
        unset "$__mac_v"
    fi
}

# Check bash-completion's search order without sourcing other completion scripts.
__mac_has_native_stub() {
    local loader=$1 word=$2 name=${2##*/} dir prefix file command_path source_info REPLY
    local user_dir=${BASH_COMPLETION_USER_DIR:-${XDG_DATA_HOME:-${HOME:-}/.local/share}/bash-completion}
    local -a dirs=() paths=() roots prefixes=('') files
    if [[ $loader == _comp_complete_load ]]; then
        IFS=: read -r -a roots <<< "$user_dir"
        for dir in "${roots[@]}"; do
            [[ -n $dir ]] && dirs+=("$dir/completions")
        done
        if [[ -n ${_comp__base_directory-} ]]; then
            dirs+=("$_comp__base_directory/completions")
        fi
        if command_path=$(type -P -- "$word"); then
            if declare -F _comp_abspath >/dev/null; then
                _comp_abspath "$command_path"
                command_path=$REPLY
            fi
        else
            command_path=$word
        fi
        [[ $command_path == /* ]] && paths+=("${command_path%/*}")
        if declare -F _comp_realcommand >/dev/null && _comp_realcommand "$command_path"; then
            paths+=("${REPLY%/*}")
        fi
        IFS=: read -r -a roots <<< "$PATH"
        for dir in "${paths[@]}" "${roots[@]}"; do
            dir=${dir%/}
            if [[ $dir == ?*/bin || $dir == ?*/sbin ]]; then
                dirs+=("${dir%/*}/share/bash-completion/completions")
            fi
        done
        prefixes+=(_)
    else
        dirs=("$user_dir/completions")
    fi
    IFS=: read -r -a roots <<< "${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    for dir in "${roots[@]}"; do
        [[ -n $dir ]] && dirs+=("$dir/bash-completion/completions")
    done
    if [[ $loader == _completion_loader ]] &&
        source_info=$(shopt -s extdebug; declare -F __load_completion); then
        file=${source_info#* }
        file=${file#* }
        [[ $file == */* ]] && dirs+=("${file%/*}/completions") || dirs+=(./completions)
    fi
    for prefix in "${prefixes[@]}"; do
        files=("$prefix$name" "$prefix$name.bash")
        [[ $loader == _completion_loader ]] && files+=("_$name")
        for dir in "${dirs[@]}"; do
            for file in "${files[@]}"; do
                [[ -f $dir/$file && -r $dir/$file ]] || continue
                command grep -q '^complete -F __mise_complete_' "$dir/$file"
                return $?
            done
        done
    done
    return 1
}

__mac_load_native() {
    local name=${1##*/} spec loader path_spec
    # Bash 3.2 has no default compspec, and Bash 4 and later fail here until one is
    # set. This builtin call has the same status as the capture below without a fork.
    complete -p -D >/dev/null 2>&1 || return 1
    spec=$(complete -p -D 2>/dev/null) || return 1
    case $spec in
        *' -F _comp_complete_load '*) loader=_comp_complete_load ;;
        *' -F _completion_loader '*) loader=_completion_loader ;;
        *) return 1 ;;
    esac
    __mac_has_native_stub "$loader" "$1" || return 1
    if [[ $1 != "$name" ]]; then
        path_spec=$(complete -p -- "$1" 2>/dev/null) || path_spec=
    fi
    "$loader" "$@" || :
    spec=$(complete -p "$name" 2>/dev/null) || spec=
    [[ $spec == *' -F __mise_complete_'* ]] && return 0
    # bash-completion can install a fallback if the stub cannot be loaded.
    if [[ $1 != "$name" ]]; then
        complete -r -- "$1" 2>/dev/null || :
        eval "$path_spec"
    fi
    complete -F __mac_complete "$name"
    return 1
}

__mac_offer() {
    local name=$1 __mac_i previous
    if { declare -F "$name" || alias "$name"; } >/dev/null 2>&1; then return 0; fi
    if ! __mac_index "$name"; then
        [[ $(type -t -- "$name") == file ]] || return 0
        previous=$(complete -p "$name" 2>/dev/null) || previous=
        [[ $previous == *' -F __mise_complete_'* ]] && return 0
        __mac_owned+=("$name")
        local -a __mac_keys=("${!__mac_owned[@]}")
        __mac_i=${__mac_keys[${#__mac_keys[@]}-1]}
        __mac_index_set "$name" "$__mac_i"
        __mac_previous[__mac_i]=$previous
        complete -F __mac_complete "$name"
    fi
    __mac_seen[__mac_i]=1
    __mac_selection[__mac_i]=$3
    __mac_names[__mac_i]=$2
}

__mac_refresh() {
    local previous_status=$? name i spec plan path_state registry_state key plan_status=0
    local -a __mac_seen=()
    path_state=$("$__mac_bin" path-state) || path_state=
    registry_state=${path_state#* }
    key=$PWD$'\x1f'$PATH$'\x1f'${__MISE_SESSION-}$'\x1f'$path_state
    # An invalid registry can only recover after a registry change or a forced refresh.
    if [[ ${1-} == --force ||
          ( ( -z $registry_state || ${__mac_bad_registry_state-} != "$registry_state" ) &&
            ( -z $path_state || ( ${__mac_key-} != "$key" && ${__mac_failed_key-} != "$key" ) ) ) ]]; then
        unset __mac_bad_registry_state __mac_failed_key
        if plan=$("$__mac_bin" plan bash); then
            __mac_key=$key
        else
            plan_status=$?
            unset __mac_key
            # Do not retry, or repeat mise's error, until the inputs change.
            __mac_failed_key=$key
            plan=
            if [[ $plan_status == 3 ]]; then  # Invalid custom registry
                __mac_bad_registry_state=$registry_state
            else
                printf '%s\n' 'mise-auto-completions: scan failed; not retrying until the directory, PATH or mise session changes. Run mise-auto-completions-refresh to retry.' >&2
            fi
        fi
        __mac_plan=$plan
    fi
    eval "${__mac_plan-}"
    for i in "${!__mac_owned[@]}"; do
        [[ ${__mac_seen[i]-} ]] && continue
        name=${__mac_owned[i]}
        spec=$(complete -p "$name" 2>/dev/null) || spec=
        [[ $spec == *' -F __mise_complete_'* ]] && continue
        if [[ $spec == "complete -F __mac_complete $name" ]]; then
            complete -r "$name"
            eval "${__mac_previous[i]}"
        fi
        __mac_index_set "$name"
        unset '__mac_owned[i]' '__mac_previous[i]' '__mac_selection[i]' '__mac_names[i]'
    done
    if [[ ${1-} == --force ]]; then return "$plan_status"; fi
    return "$previous_status"
}

mise-auto-completions-refresh() {
    __mac_refresh --force
}

__mac_queue_notice() {
    local header=${1%%$'\n'*} key
    [[ $- == *i* && $header == 'notice '* ]] || return 0
    key=${header#'notice '}
    [[ " ${__mac_notified-} " != *" $key "* ]] || return 0
    __mac_notified="${__mac_notified-} $key"
    __mac_pending_notices=${__mac_pending_notices-}${1#*$'\n'}$'\n'
}

__mac_show_notices() {
    local previous_status=$?
    if [[ -n ${__mac_pending_notices-} ]]; then
        printf '%s' "$__mac_pending_notices" >&2
        __mac_pending_notices=
    fi
    return "$previous_status"
}

# Source in a subshell so vendor functions, aliases and registrations disappear
# together. Emit quoted replies and completion options back to Readline's shell.
__mac_dispatch() (
    local name=$1 canonical=$2 file=$3 previous=$4 current=$5 preceding=$6
    local runtime=${file#*$'\n'}
    if [[ $runtime != "$file" ]]; then
        export PATH="$runtime:$PATH"
        file=${file%%$'\n'*}
    fi
    local spec entry fn='' fallback='' plusdirs=''
    local -a options=()
    if [[ -n $file ]]; then
        complete -r "$name" 2>/dev/null || :
        complete -r "$canonical" 2>/dev/null || :
        source "$file" >/dev/null
        spec=$(complete -p "$name" 2>/dev/null) || spec=$(complete -p "$canonical" 2>/dev/null) || spec=$previous
    else
        spec=$previous
    fi
    if [[ -z $spec ]]; then
        if type -t compopt >/dev/null; then
            printf 'compopt -o bashdefault -o default 2>/dev/null || :\n' >&3
        else
            # Bash 3.2 cannot set completion options for the current request.
            local prefix=${COMP_LINE:0:COMP_POINT}
            prefix=${prefix%"$current"}
            while IFS= read -r entry; do
                case $prefix in
                    *\"|*\') ;; # Readline already has an opening quote.
                    *) printf -v entry '%q' "$entry" ;;
                esac
                printf 'COMPREPLY+=(%q)\n' "$entry" >&3
            done < <(compgen -f -- "$current")
        fi
        return 0
    fi
    # complete -p prints shell-quoted arguments suitable for re-evaluation.
    eval "set -- ${spec#complete }"
    while (( $# > 1 )); do
        case $1 in
            -F) fn=$2; shift 2 ;;
            -o)
                if type -t compopt >/dev/null; then
                    printf 'compopt -o %q 2>/dev/null || :\n' "$2" >&3
                else
                    # Bash 3.2 has no per-invocation compopt builtin.
                    case $2 in
                        default|bashdefault) fallback=-f ;;
                        dirnames) fallback=-d ;;
                        plusdirs) plusdirs=-d ;;
                    esac
                fi
                shift 2 ;;
            *) options+=("$1"); shift ;;
        esac
    done

    # A completer can change Readline options dynamically as well.
    if type -t compopt >/dev/null; then
        compopt() {
            if [[ $1 == -o || $1 == +o ]]; then
                printf 'compopt' >&3
                printf ' %q' "$@" >&3
                printf ' 2>/dev/null || :\n' >&3
            else
                builtin compopt "$@"
            fi
        }
    fi
    COMPREPLY=()
    if [[ -n $fn && ${#options[@]} == 0 ]]; then
        "$fn" "$name" "$current" "$preceding" >/dev/null
    else
        # Let Bash handle -W, -A, -G, filters, prefixes and suffixes.
        if [[ -n $fn ]]; then
            local -a saved_words=("${COMP_WORDS[@]}")
            local saved_line=$COMP_LINE saved_point=$COMP_POINT saved_cword=$COMP_CWORD
            __mac_compgen_handler() {
                COMP_WORDS=("${saved_words[@]}") COMP_LINE=$saved_line COMP_POINT=$saved_point COMP_CWORD=$saved_cword
                "$fn" "$name" "$current" "$preceding"
            }
            options+=(-F __mac_compgen_handler)
        fi
        while IFS= read -r entry; do COMPREPLY+=("$entry"); done < <(compgen "${options[@]}" -- "$current" 2>/dev/null)
    fi
    if [[ -n $plusdirs || ( -n $fallback && ${#COMPREPLY[@]} == 0 ) ]]; then
        while IFS= read -r entry; do COMPREPLY+=("$entry"); done < <(compgen "${plusdirs:-$fallback}" -- "$current")
    fi
    for entry in "${COMPREPLY[@]}"; do printf 'COMPREPLY+=(%q)\n' "$entry" >&3; done
    return 0
)

__mac_complete() {
    local name=${1##*/} __mac_i file reply visible
    COMPREPLY=()
    __mac_index "$name" || return 0
    if [[ -z ${__mac_previous[__mac_i]} ]] && __mac_load_native "$@"; then
        # Bash retries the request using the newly registered mise loader.
        return 124
    fi
    file=
    # A filesystem rename can leave Bash's command hash stale.
    visible=$(type -aP -- "$name") || visible=
    visible=${visible%%$'\n'*}
    if [[ $1 != */* || $1 -ef $visible ]]; then
        if ! file=$("$__mac_bin" script "$name" "$visible" "${__mac_selection[__mac_i]}" 2>/dev/null); then
            __mac_queue_notice "$file"
            file=
        fi
    fi
    reply=$(__mac_dispatch "$name" "${__mac_names[__mac_i]}" "$file" "${__mac_previous[__mac_i]}" "$2" "$3" 3>&1 >&2)
    eval "$reply"
}

# Index names owned by an earlier activation in this shell.
for __mac_i in "${!__mac_owned[@]}"; do
    __mac_index_set "${__mac_owned[__mac_i]}" "$__mac_i"
done
unset __mac_i

if declare -p chpwd_functions >/dev/null 2>&1 && [[ " ${chpwd_functions[*]} " != *' __mac_refresh '* ]]; then
    chpwd_functions+=(__mac_refresh)
fi
if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a'* ]]; then
    [[ " ${PROMPT_COMMAND[*]} " == *' __mac_refresh '* ]] || PROMPT_COMMAND+=(__mac_refresh)
    [[ " ${PROMPT_COMMAND[*]} " == *' __mac_show_notices '* ]] || PROMPT_COMMAND+=(__mac_show_notices)
else
    if [[ $'\n'${PROMPT_COMMAND-}$'\n' != *$'\n__mac_refresh\n'* ]]; then
        PROMPT_COMMAND=${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__mac_refresh
    fi
    if [[ $'\n'${PROMPT_COMMAND-}$'\n' != *$'\n__mac_show_notices\n'* ]]; then
        PROMPT_COMMAND=${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__mac_show_notices
    fi
fi
__mac_refresh --force
