# Source after compinit and any existing Cargo completion setup.
_cargo-deploy() {
    local kind value
    local -a candidates
    local -A opt_args
    while IFS= read -r -d $'\0' kind && IFS= read -r -d $'\0' value; do
        case $kind in
            file|directory)
                compset -P '*=' || true
                compset -P '-i' || true
                if [[ $kind == directory ]]; then
                    _files -/
                else
                    _files
                fi
                ;;
            ssh)
                compset -P '*@' || true
                _ssh_hosts
                ;;
            *) candidates+=("$value") ;;
        esac
    done < <(command cargo-deploy complete "$((CURRENT-1))" -- \
        "${(@Q)words}" 2>/dev/null)
    (( ${#candidates} )) && compadd -- "${candidates[@]}"
    return 0
}

_cargo_deploy_dispatch() {
    local -i i
    for ((i=2; i<CURRENT; i++)); do
        case $words[i] in
            --color|--config|-C|-Z) ((i++)) ;;
            -*|+*) ;;
            deploy)
                local -a words=("${(@)words[i,-1]}")
                local -i CURRENT=$((CURRENT-i+1))
                _cargo-deploy
                return ;;
            *) break ;;
        esac
    done
    if [[ -n ${_cargo_deploy_original-} ]]; then
        "$_cargo_deploy_original" "$@"
    else
        compadd -- deploy
    fi
}

if (( $+functions[compdef] )); then
    if [[ ${_comps[cargo]-} != _cargo_deploy_dispatch ]]; then
        typeset -g _cargo_deploy_original=${_comps[cargo]-}
    fi
    compdef _cargo-deploy cargo-deploy
    compdef _cargo_deploy_dispatch cargo
else
    print -u2 'cargo deploy completions: run compinit before sourcing'
fi
