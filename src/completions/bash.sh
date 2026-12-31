# Source after bash-completion and any existing Cargo completion script.
_cargo_deploy_candidates() {
    local kind value item prefix current_word=${words[cword]}
    local -a saved
    COMPREPLY=()
    compopt -o filenames 2>/dev/null || :
    while IFS= read -r -d '' kind && IFS= read -r -d '' value; do
        case $kind in
            file|directory)
                prefix=
                case $value in
                    --*=*) prefix=${value%%=*}= ;;
                    -i*) prefix=-i ;;
                esac
                value=${value#"$prefix"}
                saved=("${COMPREPLY[@]}")
                COMPREPLY=()
                if declare -F _filedir >/dev/null; then
                    local cur=$value
                    if [[ $kind == directory ]]; then _filedir -d
                    else _filedir; fi
                else
                    local mode=f
                    [[ $kind == directory ]] && mode=d
                    while IFS= read -r item; do
                        COMPREPLY+=("$item")
                    done < <(compgen -"$mode" -- "$value")
                fi
                for ((item=0; item<${#COMPREPLY[@]}; item++)); do
                    COMPREPLY[item]=$prefix${COMPREPLY[item]}
                done
                COMPREPLY=("${saved[@]}" "${COMPREPLY[@]}")
                ;;
            ssh)
                saved=("${COMPREPLY[@]}")
                COMPREPLY=()
                if declare -F _known_hosts_real >/dev/null; then
                    _known_hosts_real -a -- "$value"
                elif declare -F _comp_compgen_known_hosts >/dev/null; then
                    _comp_compgen_known_hosts -a -- "$value"
                fi
                COMPREPLY=("${saved[@]}" "${COMPREPLY[@]}")
                ;;
            *) COMPREPLY+=("$value") ;;
        esac
    done < <(command cargo-deploy complete --quoted "$cword" -- \
        "${words[@]}" 2>/dev/null)
    # Readline replaces only the suffix after a word break such as '='.
    if declare -F __ltrim_colon_completions >/dev/null; then
        __ltrim_colon_completions "$current_word"
    fi
    if [[ $current_word == *=* && $COMP_WORDBREAKS == *=* ]]; then
        prefix=${current_word%%=*}=
        for ((item=0; item<${#COMPREPLY[@]}; item++)); do
            COMPREPLY[item]=${COMPREPLY[item]#"$prefix"}
        done
    fi
}

_cargo-deploy() {
    local cur prev cword
    local -a words
    if declare -F _get_comp_words_by_ref >/dev/null; then
        _get_comp_words_by_ref -n =: cur prev words cword
    else
        words=("${COMP_WORDS[@]}")
        cword=$COMP_CWORD
    fi
    _cargo_deploy_candidates
}

_cargo_deploy_dispatch() {
    local cur prev cword i
    local -a words
    if declare -F _get_comp_words_by_ref >/dev/null; then
        _get_comp_words_by_ref -n =: cur prev words cword
    else
        words=("${COMP_WORDS[@]}")
        cword=$COMP_CWORD
    fi
    for ((i=1; i<cword; i++)); do
        case ${words[i]} in
            --color|--config|-C|-Z) ((i++)) ;;
            -*|+*) ;;
            deploy)
                words=("${words[@]:i}")
                cword=$((cword-i))
                _cargo_deploy_candidates
                return ;;
            *) break ;;
        esac
    done
    if [[ -n ${_cargo_deploy_original-} ]]; then
        "$_cargo_deploy_original" "$@"
    else
        COMPREPLY=()
        [[ deploy == "${words[cword]}"* ]] && COMPREPLY=(deploy)
    fi
}

_cargo_deploy_register() {
    local spec pattern='-F[[:space:]]+([^[:space:]]+)'
    spec=$(complete -p cargo 2>/dev/null)
    if [[ $spec =~ $pattern ]] &&
        [[ ${BASH_REMATCH[1]} != _cargo_deploy_dispatch ]]; then
        _cargo_deploy_original=${BASH_REMATCH[1]}
    fi
    complete -o filenames -F _cargo-deploy cargo-deploy
    # Bash 3.2 cannot set completion options dynamically with compopt.
    complete -o filenames -F _cargo_deploy_dispatch cargo
}
_cargo_deploy_register
unset -f _cargo_deploy_register
