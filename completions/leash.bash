# Bash completion for leash

_leash() {
    local cword=$COMP_CWORD
    local cur="${COMP_WORDS[cword]}"
    local arg_cur="$2"

    local i=1
    local cmd_idx=-1
    local expecting=""
    while [ "$i" -lt "$cword" ]; do
        case "${COMP_WORDS[i]}" in
            --)
                cmd_idx=$((i + 1))
                break
                ;;
            --keep|--grace|--completions)
                if [ $((i + 1)) -lt "$cword" ] && [ "${COMP_WORDS[i + 1]}" = "=" ]; then
                    if [ $((i + 2)) -eq "$cword" ]; then
                        expecting="${COMP_WORDS[i]}"
                        break
                    fi
                    i=$((i + 3))
                else
                    if [ $((i + 1)) -eq "$cword" ]; then
                        expecting="${COMP_WORDS[i]}"
                        break
                    fi
                    i=$((i + 2))
                fi
                ;;
            --keep=*|--grace=*|--completions=*|--interactive|--quiet|--help|--version)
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
            local shell_prefix="$cur"
            if [ "$cur" = "=" ]; then
                if [ -n "$COMP_LINE" ]; then
                    case "${COMP_LINE:0:COMP_POINT}" in
                        *--completions=) shell_prefix="" ;;
                    esac
                elif [ -z "$arg_cur" ]; then
                    shell_prefix=""
                fi
            fi
            COMPREPLY=($(compgen -W "bash zsh fish" -- "$shell_prefix" || true))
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
                case "$COMP_WORDBREAKS" in
                    *=*)
                        for sh in bash zsh fish; do
                            case "$sh" in
                                "$prefix"*) COMPREPLY+=("$sh") ;;
                            esac
                        done
                        ;;
                    *)
                        for sh in bash zsh fish; do
                            case "$sh" in
                                "$prefix"*) COMPREPLY+=("--completions=$sh") ;;
                            esac
                        done
                        ;;
                esac
                return 0
                ;;
            -*)
                COMPREPLY=($(compgen -W "--keep --grace --interactive --quiet --completions --help --version --" -- "$cur" || true))
                return 0
                ;;
        esac
        cmd_idx=$cword
    fi

    if declare -F _comp_command_offset >/dev/null 2>&1; then
        local words
        unset -v words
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
