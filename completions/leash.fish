# Fish completion for leash

function __leash_no_subcommand
    set -l tokens (commandline -opc)
    set -e tokens[1]
    set -l expect_value 0
    for tok in $tokens
        if test $expect_value -eq 1
            set expect_value 0
            continue
        end
        switch $tok
            case --
                return 1
            case --keep --grace --completions
                set expect_value 1
            case '--keep=*' '--grace=*' '--completions=*' --interactive --quiet --help --version '-*'
                continue
            case '*'
                return 1
        end
    end
    return 0
end

function __leash_complete_command
    set -l tokens (commandline -opc)
    set -l cur (commandline -ct)
    set -e tokens[1]
    set -l expect_value 0
    set -l cmd_tokens
    set -l in_cmd 0

    for tok in $tokens
        if test $in_cmd -eq 1
            set -a cmd_tokens $tok
            continue
        end
        if test $expect_value -eq 1
            set expect_value 0
            continue
        end
        switch $tok
            case --
                set in_cmd 1
            case --keep --grace --completions
                set expect_value 1
            case '--keep=*' '--grace=*' '--completions=*' --interactive --quiet --help --version '-*'
                continue
            case '*'
                set in_cmd 1
                set -a cmd_tokens $tok
        end
    end

    if test $expect_value -eq 1
        return
    end

    if test (count $cmd_tokens) -eq 0
        if test $in_cmd -eq 0; and string match -q -- '-*' $cur
            return
        end
        complete -C -- "$cur"
    else
        set -l joined (string join ' ' -- (string escape -- $cmd_tokens))
        complete -C -- "$joined $cur"
    end
end

complete -c leash -f
complete -c leash -n __leash_no_subcommand -l keep -x -d 'Spare leftover processes matching PATTERN'
complete -c leash -n __leash_no_subcommand -l grace -x -d 'Seconds between SIGTERM and SIGKILL'
complete -c leash -n __leash_no_subcommand -l interactive -d 'Choose what to kill and what to keep'
complete -c leash -n __leash_no_subcommand -l quiet -d 'Do not print the summary'
complete -c leash -n __leash_no_subcommand -l completions -x -a 'bash zsh fish' -d 'Print shell completion script and exit'
complete -c leash -n __leash_no_subcommand -l help -d 'Print this help and exit'
complete -c leash -n __leash_no_subcommand -l version -d 'Print the version and exit'
complete -c leash -xa '(__leash_complete_command)'
