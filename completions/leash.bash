# Bash completion for leash

_leash() {
    local cur prev words cword
    if declare -F _comp_initialize >/dev/null 2>&1; then
        _comp_initialize -n = -- "$@" || return
    elif declare -F _init_completion >/dev/null 2>&1; then
        _init_completion -n = || return
    else
        cur="${COMP_WORDS[COMP_CWORD]}"
        prev="${COMP_WORDS[COMP_CWORD - 1]}"
        words=("${COMP_WORDS[@]}")
        cword=$COMP_CWORD
    fi

    local i=1
    local cmd_idx=-1
    local expecting=""
    while [ "$i" -lt "$cword" ]; do
        case "${words[i]}" in
            --)
                cmd_idx=$((i + 1))
                break
                ;;
            --keep|--grace|--completions)
                if [ $((i + 1)) -lt "$cword" ] && [ "${words[i + 1]}" = "=" ]; then
                    if [ $((i + 2)) -eq "$cword" ]; then
                        expecting="${words[i]}"
                        break
                    fi
                    i=$((i + 3))
                else
                    if [ $((i + 1)) -eq "$cword" ]; then
                        expecting="${words[i]}"
                        break
                    fi
                    i=$((i + 2))
                fi
                ;;
            --keep=*|--grace=*|--completions=*|--quiet|--help|--version)
                i=$((i + 1))
                ;;
            -*)
                i=$((i + 1))
                ;;
            *)
                cmd_idx=$i
                break
                ;;
        esac
    done

    case "$expecting" in
        --keep|--grace)
            COMPREPLY=()
            return 0
            ;;
        --completions)
            COMPREPLY=($(compgen -W "bash zsh fish" -- "$cur" || true))
            return 0
            ;;
    esac

    if [ "$cmd_idx" -lt 0 ]; then
        case "$cur" in
            --keep=*|--grace=*)
                COMPREPLY=()
                return 0
                ;;
            --completions=*)
                local prefix="${cur#--completions=}"
                local sh
                COMPREPLY=()
                for sh in bash zsh fish; do
                    case "$sh" in
                        "$prefix"*) COMPREPLY+=("--completions=$sh") ;;
                    esac
                done
                return 0
                ;;
            -*)
                COMPREPLY=($(compgen -W "--keep --grace --quiet --completions --help --version --" -- "$cur" || true))
                return 0
                ;;
        esac
        cmd_idx=$cword
    fi

    if declare -F _comp_command_offset >/dev/null 2>&1; then
        _comp_command_offset "$cmd_idx"
    elif declare -F _command_offset >/dev/null 2>&1; then
        _command_offset "$cmd_idx"
    elif [ "$cmd_idx" -eq "$cword" ]; then
        local IFS=$'\n'
        if [[ "$cur" == */* ]]; then
            COMPREPLY=($(compgen -f -- "$cur" || true))
        else
            COMPREPLY=($(compgen -c -- "$cur" || true))
        fi
    else
        local IFS=$'\n'
        COMPREPLY=($(compgen -f -- "$cur" || true))
    fi
}

complete -F _leash leash
