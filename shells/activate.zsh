typeset -gA __mise_auto_completions_previous __mise_auto_completions_selection __mise_auto_completions_names

__mise_auto_completions_native() {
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

__mise_auto_completions_offer() {
  local name=$1 loader="__mise_auto_completions_complete $1" binding=${_comps[$1]-}
  (( ! $+functions[$name] && ! $+aliases[$name] && ! $+builtins[$name] && $+commands[$name] )) || return 0
  __mise_auto_completions_next[$name]=1
  if [[ $binding != "$loader" ]]; then
    __mise_auto_completions_native "$name" && return 0
    # A later compinit can restore the original binding. Respect other edits.
    if (( ${+__mise_auto_completions_previous[$name]} )) && [[ -n $binding && $binding != "${__mise_auto_completions_previous[$name]}" ]]; then
      return 0
    fi
    __mise_auto_completions_previous[$name]=$binding
    compdef "$loader" "$name"
  fi
  __mise_auto_completions_names[$name]=$2
  __mise_auto_completions_selection[$name]=$3
}

__mise_auto_completions_refresh() {
  emulate -L zsh
  # This run covers any directory change made earlier in the current command line.
  typeset -g __mise_auto_completions_line_running=0
  (( $+functions[compdef] )) && [[ ${(t)_comps} == association* ]] || return 0
  local -A __mise_auto_completions_next
  local name plan path_state registry_state key plan_status=0
  path_state=$("$__mise_auto_completions_bin" path-state) || path_state=''
  registry_state=${path_state#* }
  key=$PWD$'\x1f'$PATH$'\x1f'${__MISE_SESSION-}$'\x1f'$path_state
  # An invalid registry can only recover after a registry change or a forced refresh.
  if [[ ${1-} == --force ||
        ( ( -z $registry_state || ${__mise_auto_completions_bad_registry_state-} != "$registry_state" ) &&
          ( -z $path_state || ( ${__mise_auto_completions_key-} != "$key" && ${__mise_auto_completions_failed_key-} != "$key" ) ) ) ]]; then
    unset __mise_auto_completions_bad_registry_state __mise_auto_completions_failed_key
    if plan=$("$__mise_auto_completions_bin" plan zsh); then
      typeset -g __mise_auto_completions_key=$key
    else
      plan_status=$?
      unset __mise_auto_completions_key
      # Do not retry, or repeat mise's error, until the inputs change.
      typeset -g __mise_auto_completions_failed_key=$key
      plan=''
      if [[ $plan_status == 3 ]]; then  # Invalid custom registry
        typeset -g __mise_auto_completions_bad_registry_state=$registry_state
      else
        print -u2 -r -- 'mise-auto-completions: scan failed; not retrying until the directory, PATH or mise session changes. Run mise-auto-completions-refresh to retry.'
      fi
    fi
    typeset -g __mise_auto_completions_plan=$plan
  fi
  eval "$__mise_auto_completions_plan"
  for name in "${(@k)__mise_auto_completions_previous}"; do
    (( ${+__mise_auto_completions_next[$name]} )) && continue
    __mise_auto_completions_native "$name" && continue
    if [[ ${_comps[$name]-} == "__mise_auto_completions_complete $name" ]]; then
      if [[ -n ${__mise_auto_completions_previous[$name]} ]]; then
        compdef "${__mise_auto_completions_previous[$name]}" "$name"
      else
        compdef -d "$name"
      fi
    fi
    unset "__mise_auto_completions_previous[$name]" "__mise_auto_completions_selection[$name]" "__mise_auto_completions_names[$name]"
  done
  if [[ ${1-} == --force ]]; then return $plan_status; fi
  return 0
}

# Tab completion needs a prompt, and the precmd run after a command line sees its
# final directory, PATH and PATH metadata. Leave the chpwd run to that precmd
# when a command line is running and our precmd hook is still registered. Run at
# once when no precmd is coming, such as after `precmd_functions=()`.
__mise_auto_completions_precmd_registered() {
  emulate -L zsh
  (( ${precmd_functions[(Ie)__mise_auto_completions_refresh]} ))
}

__mise_auto_completions_preexec() {
  [[ -o interactive ]] && __mise_auto_completions_precmd_registered && typeset -g __mise_auto_completions_line_running=1
  return 0
}

__mise_auto_completions_chpwd() {
  (( ${__mise_auto_completions_line_running-0} )) && __mise_auto_completions_precmd_registered || __mise_auto_completions_refresh
  return 0
}

mise-auto-completions-refresh() {
  if ! (( $+functions[compdef] )) || [[ ${(t)_comps} != association* ]]; then
    print -u2 'mise-auto-completions-refresh: run compinit first'
    return 1
  fi
  __mise_auto_completions_refresh --force
}

__mise_auto_completions_queue_notice() {
  local header=${1%%$'\n'*} key
  [[ -o interactive && $header == 'notice '* ]] || return 0
  key=${header#'notice '}
  [[ " ${__mise_auto_completions_notified-} " != *" $key "* ]] || return 0
  typeset -g __mise_auto_completions_notified="${__mise_auto_completions_notified-} $key"
  typeset -g __mise_auto_completions_pending_notices=${__mise_auto_completions_pending_notices-}${1#*$'\n'}$'\n'
}

# The plan reports a skipped, untrusted project registry once for each distinct
# key in a shell session.
__mise_auto_completions_untrusted() {
  __mise_auto_completions_queue_notice "notice untrusted-$1"$'\n'"$2"
}

__mise_auto_completions_show_notices() {
  if [[ -n ${__mise_auto_completions_pending_notices-} ]]; then
    printf '%s' "$__mise_auto_completions_pending_notices" >&2
    __mise_auto_completions_pending_notices=''
  fi
}

__mise_auto_completions_load_script() {
  setopt localoptions localtraps
  # Abort this completion without ZLE's interruption message. The helper
  # handles the terminal's SIGINT and cleans up its generator group.
  TRAPINT() { return 130; }
  __mise_auto_completions_artifact=$("$__mise_auto_completions_bin" script "$@" 2>/dev/null)
}

__mise_auto_completions_complete() {
  local __mise_auto_completions_name=$1 __mise_auto_completions_visible __mise_auto_completions_artifact='' __mise_auto_completions_file __mise_auto_completions_runtime __mise_auto_completions_handler
  shift
  local __mise_auto_completions_canonical=${__mise_auto_completions_names[$__mise_auto_completions_name]}
  # Zsh also dispatches a basename's handler for an explicit path.
  if ! __mise_auto_completions_visible=$(whence -p -- "$__mise_auto_completions_name") ||
    [[ ${words[1]-} == */* && ! ${words[1]} -ef $__mise_auto_completions_visible ]] ||
    ! __mise_auto_completions_load_script "$__mise_auto_completions_name" "$__mise_auto_completions_visible" "${__mise_auto_completions_selection[$__mise_auto_completions_name]}"; then
    __mise_auto_completions_queue_notice "$__mise_auto_completions_artifact"
    __mise_auto_completions_handler=${__mise_auto_completions_previous[$__mise_auto_completions_name]}
    if [[ -n $__mise_auto_completions_handler ]]; then eval "$__mise_auto_completions_handler"; else _default "$@"; fi
    return $?
  fi

  __mise_auto_completions_file=${__mise_auto_completions_artifact%%$'\n'*}
  __mise_auto_completions_runtime=${__mise_auto_completions_artifact#*$'\n'}
  local -x PATH=$PATH
  if [[ $__mise_auto_completions_runtime != "$__mise_auto_completions_artifact" ]]; then
    PATH="$__mise_auto_completions_runtime:$PATH"
  fi

  local -A _comps=( "${(@kv)_comps}" ) _services=( "${(@kv)_services}" )
  local -A _patcomps=( "${(@kv)_patcomps}" ) _postpatcomps=( "${(@kv)_postpatcomps}" )
  _comps[$__mise_auto_completions_canonical]="__mise_auto_completions_complete $__mise_auto_completions_canonical"
  local service=$__mise_auto_completions_canonical
  local -a words=( "${words[@]}" )
  words[1]=$__mise_auto_completions_canonical
  local __mise_auto_completions_function=${__mise_auto_completions_file:t} __mise_auto_completions_helper __mise_auto_completions_rc=0 __mise_auto_completions_matches=${compstate[nmatches]:-0}
  local -a __mise_auto_completions_saved __mise_auto_completions_loaded
  local -A __mise_auto_completions_bodies=( "${(@kv)functions}" )
  {
    # Some generators define their helpers only if those names are free.
    for __mise_auto_completions_helper in "${(@k)functions[(I)${(b)__mise_auto_completions_function}(|_*)]}" "${(@k)functions[(I)_${(b)__mise_auto_completions_function}_*]}"; do
      functions -c "$__mise_auto_completions_helper" "__mise_auto_completions_saved_$__mise_auto_completions_helper" || return 1
      __mise_auto_completions_saved+=( "$__mise_auto_completions_helper" )
      unfunction "$__mise_auto_completions_helper"
    done
    autoload -Uz "$__mise_auto_completions_file" || return 1
    "$__mise_auto_completions_function" "$@" || __mise_auto_completions_rc=$?
    __mise_auto_completions_handler=${_comps[$__mise_auto_completions_canonical]-}
    if [[ ${compstate[nmatches]:-0} == "$__mise_auto_completions_matches" && -n $__mise_auto_completions_handler &&
          $__mise_auto_completions_handler != "__mise_auto_completions_complete "* ]]; then
      __mise_auto_completions_rc=0
      eval "$__mise_auto_completions_handler" || __mise_auto_completions_rc=$?
    fi
  } always {
    __mise_auto_completions_loaded=( "${(@k)functions_source[(R)${(b)__mise_auto_completions_file}]}" )
    for __mise_auto_completions_helper in "${__mise_auto_completions_loaded[@]}"; do
      unfunction -- "$__mise_auto_completions_helper"
      if (( ${+__mise_auto_completions_bodies[$__mise_auto_completions_helper]} )); then
        functions[$__mise_auto_completions_helper]=${__mise_auto_completions_bodies[$__mise_auto_completions_helper]}
      fi
    done
    for __mise_auto_completions_helper in "${__mise_auto_completions_saved[@]}"; do
      functions -c "__mise_auto_completions_saved_$__mise_auto_completions_helper" "$__mise_auto_completions_helper"
      unfunction "__mise_auto_completions_saved_$__mise_auto_completions_helper"
    done
  }
  return $__mise_auto_completions_rc
}

autoload -Uz add-zsh-hook
zmodload zsh/parameter
add-zsh-hook -d chpwd __mise_auto_completions_refresh  # Hook of an earlier activation in this shell
add-zsh-hook chpwd __mise_auto_completions_chpwd
add-zsh-hook preexec __mise_auto_completions_preexec
add-zsh-hook precmd __mise_auto_completions_refresh
add-zsh-hook precmd __mise_auto_completions_show_notices
__mise_auto_completions_refresh --force
