# Indexed arrays keep this hook usable with macOS's Bash 3.2.
__mise_auto_completions_index() {
    local i
    for i in "${!__mise_auto_completions_owned[@]}"; do
        if [[ ${__mise_auto_completions_owned[i]} == "$1" ]]; then __mise_auto_completions_i=$i; return 0; fi
    done
    return 1
}

# Check bash-completion's search order without sourcing other completion scripts.
__mise_auto_completions_has_native_stub() {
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

__mise_auto_completions_load_native() {
    local name=${1##*/} spec loader path_spec
    spec=$(complete -p -D 2>/dev/null) || return 1
    case $spec in
        *' -F _comp_complete_load '*) loader=_comp_complete_load ;;
        *' -F _completion_loader '*) loader=_completion_loader ;;
        *) return 1 ;;
    esac
    __mise_auto_completions_has_native_stub "$loader" "$1" || return 1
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
    complete -F __mise_auto_completions_complete "$name"
    return 1
}

__mise_auto_completions_offer() {
    local name=$1 __mise_auto_completions_i previous
    if declare -F "$name" >/dev/null || alias "$name" >/dev/null 2>&1; then return 0; fi
    if ! __mise_auto_completions_index "$name"; then
        [[ $(type -t -- "$name") == file ]] || return 0
        previous=$(complete -p "$name" 2>/dev/null) || previous=
        [[ $previous == *' -F __mise_complete_'* ]] && return 0
        __mise_auto_completions_owned+=("$name")
        __mise_auto_completions_index "$name"
        __mise_auto_completions_previous[__mise_auto_completions_i]=$previous
        complete -F __mise_auto_completions_complete "$name"
    fi
    __mise_auto_completions_seen[__mise_auto_completions_i]=1
    __mise_auto_completions_selection[__mise_auto_completions_i]=$3
    __mise_auto_completions_names[__mise_auto_completions_i]=$2
}

__mise_auto_completions_refresh() {
    local previous_status=$? name i spec plan path_state registry_state key plan_status=0
    local -a __mise_auto_completions_seen=()
    path_state=$("$__mise_auto_completions_bin" path-state) || path_state=
    registry_state=${path_state#* }
    key=$PWD$'\x1f'$PATH$'\x1f'${__MISE_SESSION-}$'\x1f'$path_state
    # An invalid registry can only recover after a registry change or a forced refresh.
    if [[ ${1-} == --force ||
          ( ( -z $registry_state || ${__mise_auto_completions_bad_registry_state-} != "$registry_state" ) &&
            ( -z $path_state || ${__mise_auto_completions_key-} != "$key" ) ) ]]; then
        unset __mise_auto_completions_bad_registry_state
        if plan=$("$__mise_auto_completions_bin" plan bash); then
            __mise_auto_completions_key=$key
        else
            plan_status=$?
            unset __mise_auto_completions_key
            plan=
            if [[ $plan_status == 3 ]]; then  # Invalid custom registry
                __mise_auto_completions_bad_registry_state=$registry_state
            fi
        fi
        __mise_auto_completions_plan=$plan
    fi
    eval "${__mise_auto_completions_plan-}"
    for i in "${!__mise_auto_completions_owned[@]}"; do
        [[ ${__mise_auto_completions_seen[i]-} ]] && continue
        name=${__mise_auto_completions_owned[i]}
        spec=$(complete -p "$name" 2>/dev/null) || spec=
        [[ $spec == *' -F __mise_complete_'* ]] && continue
        if [[ $spec == "complete -F __mise_auto_completions_complete $name" ]]; then
            complete -r "$name"
            eval "${__mise_auto_completions_previous[i]}"
        fi
        unset '__mise_auto_completions_owned[i]' '__mise_auto_completions_previous[i]' '__mise_auto_completions_selection[i]' '__mise_auto_completions_names[i]'
    done
    if [[ ${1-} == --force ]]; then return "$plan_status"; fi
    return "$previous_status"
}

mise-auto-completions-refresh() {
    __mise_auto_completions_refresh --force
}

__mise_auto_completions_queue_notice() {
    local header=${1%%$'\n'*} key
    [[ $- == *i* && $header == 'notice '* ]] || return 0
    key=${header#'notice '}
    [[ " ${__mise_auto_completions_notified-} " != *" $key "* ]] || return 0
    __mise_auto_completions_notified="${__mise_auto_completions_notified-} $key"
    __mise_auto_completions_pending_notices=${__mise_auto_completions_pending_notices-}${1#*$'\n'}$'\n'
}

__mise_auto_completions_show_notices() {
    local previous_status=$?
    if [[ -n ${__mise_auto_completions_pending_notices-} ]]; then
        printf '%s' "$__mise_auto_completions_pending_notices" >&2
        __mise_auto_completions_pending_notices=
    fi
    return "$previous_status"
}

# Source in a subshell so vendor functions, aliases and registrations disappear
# together. Emit quoted replies and completion options back to Readline's shell.
__mise_auto_completions_dispatch() (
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
            __mise_auto_completions_compgen_handler() {
                COMP_WORDS=("${saved_words[@]}") COMP_LINE=$saved_line COMP_POINT=$saved_point COMP_CWORD=$saved_cword
                "$fn" "$name" "$current" "$preceding"
            }
            options+=(-F __mise_auto_completions_compgen_handler)
        fi
        while IFS= read -r entry; do COMPREPLY+=("$entry"); done < <(compgen "${options[@]}" -- "$current" 2>/dev/null)
    fi
    if [[ -n $plusdirs || ( -n $fallback && ${#COMPREPLY[@]} == 0 ) ]]; then
        while IFS= read -r entry; do COMPREPLY+=("$entry"); done < <(compgen "${plusdirs:-$fallback}" -- "$current")
    fi
    for entry in "${COMPREPLY[@]}"; do printf 'COMPREPLY+=(%q)\n' "$entry" >&3; done
    return 0
)

__mise_auto_completions_complete() {
    local name=${1##*/} __mise_auto_completions_i file reply visible
    COMPREPLY=()
    __mise_auto_completions_index "$name" || return 0
    if [[ -z ${__mise_auto_completions_previous[__mise_auto_completions_i]} ]] && __mise_auto_completions_load_native "$@"; then
        # Bash retries the request using the newly registered mise loader.
        return 124
    fi
    file=
    # A filesystem rename can leave Bash's command hash stale.
    visible=$(type -aP -- "$name") || visible=
    visible=${visible%%$'\n'*}
    if [[ $1 != */* || $1 -ef $visible ]]; then
        if ! file=$("$__mise_auto_completions_bin" script "$name" "$visible" "${__mise_auto_completions_selection[__mise_auto_completions_i]}" 2>/dev/null); then
            __mise_auto_completions_queue_notice "$file"
            file=
        fi
    fi
    reply=$(__mise_auto_completions_dispatch "$name" "${__mise_auto_completions_names[__mise_auto_completions_i]}" "$file" "${__mise_auto_completions_previous[__mise_auto_completions_i]}" "$2" "$3" 3>&1 >&2)
    eval "$reply"
}

if declare -p chpwd_functions >/dev/null 2>&1 && [[ " ${chpwd_functions[*]} " != *' __mise_auto_completions_refresh '* ]]; then
    chpwd_functions+=(__mise_auto_completions_refresh)
fi
if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == 'declare -a'* ]]; then
    [[ " ${PROMPT_COMMAND[*]} " == *' __mise_auto_completions_refresh '* ]] || PROMPT_COMMAND+=(__mise_auto_completions_refresh)
    [[ " ${PROMPT_COMMAND[*]} " == *' __mise_auto_completions_show_notices '* ]] || PROMPT_COMMAND+=(__mise_auto_completions_show_notices)
else
    if [[ $'\n'${PROMPT_COMMAND-}$'\n' != *$'\n__mise_auto_completions_refresh\n'* ]]; then
        PROMPT_COMMAND=${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__mise_auto_completions_refresh
    fi
    if [[ $'\n'${PROMPT_COMMAND-}$'\n' != *$'\n__mise_auto_completions_show_notices\n'* ]]; then
        PROMPT_COMMAND=${PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}__mise_auto_completions_show_notices
    fi
fi
__mise_auto_completions_refresh --force
