typeset -gA __mac_previous __mac_selection __mac_names

__mac_native() {
  local handler=${_comps[$1]-} body
  [[ -n $handler ]] || return 1
  body=${functions[$handler]-}
  # Mise registers a live loader for Packslip scripts. Inspect the handler
  # instead of asking mise to generate a completion just to test for support.
  [[ $body == *'command mise completion zsh --tool '* ]] && return 0

  # Installed stubs are marked for autoload by compinit. Load the definition
  # without calling it, in a subshell to preserve the caller's autoload.
  [[ $body == *'builtin autoload -X'* ]] || return 1
  (
    autoload +X -- "$handler" 2>/dev/null || return 1
    [[ ${functions[$handler]-} == *'command mise completion zsh --tool '* ]]
  )
}

__mac_offer() {
  local name=$1 loader="__mac_complete $1" binding=${_comps[$1]-}
  (( ! $+functions[$name] && ! $+aliases[$name] && ! $+builtins[$name] && $+commands[$name] )) || return 0
  __mac_next[$name]=1
  if [[ $binding != "$loader" ]]; then
    __mac_native "$name" && return 0
    # A later compinit can restore the original binding. Respect other edits.
    if (( ${+__mac_previous[$name]} )) && [[ -n $binding && $binding != "${__mac_previous[$name]}" ]]; then
      return 0
    fi
    __mac_previous[$name]=$binding
    compdef "$loader" "$name"
  fi
  __mac_names[$name]=$2
  __mac_selection[$name]=$3
}

__mac_refresh() {
  emulate -L zsh
  # This run covers any directory change made earlier in the current command line.
  typeset -g __mac_line_running=0
  (( $+functions[compdef] )) && [[ ${(t)_comps} == association* ]] || return 0
  local -A __mac_next
  local name plan path_state registry_state key plan_status=0
  path_state=$("$__mac_bin" path-state) || path_state=''
  registry_state=${path_state#* }
  key=$PWD$'\x1f'$PATH$'\x1f'${__MISE_SESSION-}$'\x1f'$path_state
  # An invalid registry can only recover after a registry change or a forced refresh.
  if [[ ${1-} == --force ||
        ( ( -z $registry_state || ${__mac_bad_registry_state-} != "$registry_state" ) &&
          ( -z $path_state || ( ${__mac_key-} != "$key" && ${__mac_failed_key-} != "$key" ) ) ) ]]; then
    unset __mac_bad_registry_state __mac_failed_key
    if plan=$("$__mac_bin" plan zsh); then
      typeset -g __mac_key=$key
    else
      plan_status=$?
      unset __mac_key
      # Do not retry, or repeat mise's error, until the inputs change.
      typeset -g __mac_failed_key=$key
      plan=''
      if [[ $plan_status == 3 ]]; then  # Invalid custom registry
        typeset -g __mac_bad_registry_state=$registry_state
      else
        print -u2 -r -- 'mise-auto-completions: scan failed; not retrying until the directory, PATH or mise session changes. Run mise-auto-completions-refresh to retry.'
      fi
    fi
    typeset -g __mac_plan=$plan
  fi
  eval "$__mac_plan"
  for name in "${(@k)__mac_previous}"; do
    (( ${+__mac_next[$name]} )) && continue
    __mac_native "$name" && continue
    if [[ ${_comps[$name]-} == "__mac_complete $name" ]]; then
      if [[ -n ${__mac_previous[$name]} ]]; then
        compdef "${__mac_previous[$name]}" "$name"
      else
        compdef -d "$name"
      fi
    fi
    unset "__mac_previous[$name]" "__mac_selection[$name]" "__mac_names[$name]"
  done
  if [[ ${1-} == --force ]]; then return $plan_status; fi
  return 0
}

# Tab completion needs a prompt, and the precmd run after a command line sees its
# final directory, PATH and PATH metadata. Leave the chpwd run to that precmd
# when a command line is running and our precmd hook is still registered. Run at
# once when no precmd is coming, such as after `precmd_functions=()`.
__mac_precmd_registered() {
  emulate -L zsh
  (( ${precmd_functions[(Ie)__mac_refresh]} ))
}

__mac_preexec() {
  [[ -o interactive ]] && __mac_precmd_registered && typeset -g __mac_line_running=1
  return 0
}

__mac_chpwd() {
  (( ${__mac_line_running-0} )) && __mac_precmd_registered || __mac_refresh
  return 0
}

mise-auto-completions-refresh() {
  if ! (( $+functions[compdef] )) || [[ ${(t)_comps} != association* ]]; then
    print -u2 'mise-auto-completions-refresh: run compinit first'
    return 1
  fi
  __mac_refresh --force
}

__mac_queue_notice() {
  local header=${1%%$'\n'*} key
  [[ -o interactive && $header == 'notice '* ]] || return 0
  key=${header#'notice '}
  [[ " ${__mac_notified-} " != *" $key "* ]] || return 0
  typeset -g __mac_notified="${__mac_notified-} $key"
  typeset -g __mac_pending_notices=${__mac_pending_notices-}${1#*$'\n'}$'\n'
}

__mac_show_notices() {
  if [[ -n ${__mac_pending_notices-} ]]; then
    printf '%s' "$__mac_pending_notices" >&2
    __mac_pending_notices=''
  fi
}

__mac_load_script() {
  setopt localoptions localtraps
  # Abort this completion without ZLE's interruption message. The helper
  # handles the terminal's SIGINT and cleans up its generator group.
  TRAPINT() { return 130; }
  __mac_artifact=$("$__mac_bin" script "$@" 2>/dev/null)
}

__mac_complete() {
  local __mac_name=$1 __mac_visible __mac_artifact='' __mac_file __mac_runtime __mac_handler
  shift
  local __mac_canonical=${__mac_names[$__mac_name]}
  # Zsh also dispatches a basename's handler for an explicit path.
  if ! __mac_visible=$(whence -p -- "$__mac_name") ||
    [[ ${words[1]-} == */* && ! ${words[1]} -ef $__mac_visible ]] ||
    ! __mac_load_script "$__mac_name" "$__mac_visible" "${__mac_selection[$__mac_name]}"; then
    __mac_queue_notice "$__mac_artifact"
    __mac_handler=${__mac_previous[$__mac_name]}
    if [[ -n $__mac_handler ]]; then eval "$__mac_handler"; else _default "$@"; fi
    return $?
  fi

  __mac_file=${__mac_artifact%%$'\n'*}
  __mac_runtime=${__mac_artifact#*$'\n'}
  local -x PATH=$PATH
  if [[ $__mac_runtime != "$__mac_artifact" ]]; then
    PATH="$__mac_runtime:$PATH"
  fi

  local -A _comps=( "${(@kv)_comps}" ) _services=( "${(@kv)_services}" )
  local -A _patcomps=( "${(@kv)_patcomps}" ) _postpatcomps=( "${(@kv)_postpatcomps}" )
  _comps[$__mac_canonical]="__mac_complete $__mac_canonical"
  local service=$__mac_canonical
  local -a words=( "${words[@]}" )
  words[1]=$__mac_canonical
  local __mac_function=${__mac_file:t} __mac_helper __mac_rc=0 __mac_matches=${compstate[nmatches]:-0}
  local -a __mac_saved __mac_loaded
  local -A __mac_bodies=( "${(@kv)functions}" )
  {
    # Some generators define their helpers only if those names are free.
    for __mac_helper in "${(@k)functions[(I)${(b)__mac_function}(|_*)]}" "${(@k)functions[(I)_${(b)__mac_function}_*]}"; do
      functions -c "$__mac_helper" "__mac_saved_$__mac_helper" || return 1
      __mac_saved+=( "$__mac_helper" )
      unfunction "$__mac_helper"
    done
    autoload -Uz "$__mac_file" || return 1
    "$__mac_function" "$@" || __mac_rc=$?
    __mac_handler=${_comps[$__mac_canonical]-}
    if [[ ${compstate[nmatches]:-0} == "$__mac_matches" && -n $__mac_handler &&
          $__mac_handler != "__mac_complete "* ]]; then
      __mac_rc=0
      eval "$__mac_handler" || __mac_rc=$?
    fi
  } always {
    __mac_loaded=( "${(@k)functions_source[(R)${(b)__mac_file}]}" )
    for __mac_helper in "${__mac_loaded[@]}"; do
      unfunction -- "$__mac_helper"
      if (( ${+__mac_bodies[$__mac_helper]} )); then
        functions[$__mac_helper]=${__mac_bodies[$__mac_helper]}
      fi
    done
    for __mac_helper in "${__mac_saved[@]}"; do
      functions -c "__mac_saved_$__mac_helper" "$__mac_helper"
      unfunction "__mac_saved_$__mac_helper"
    done
  }
  return $__mac_rc
}

autoload -Uz add-zsh-hook
zmodload zsh/parameter
add-zsh-hook -d chpwd __mac_refresh  # Hook of an earlier activation in this shell
add-zsh-hook chpwd __mac_chpwd
add-zsh-hook preexec __mac_preexec
add-zsh-hook precmd __mac_refresh
add-zsh-hook precmd __mac_show_notices
__mac_refresh --force
