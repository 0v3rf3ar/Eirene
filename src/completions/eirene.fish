function __eirene_complete
    set -l words (commandline -opc)
    set -l choices (command eirene __complete $words[2..-1])
    switch "$choices[1]"
        case '@dirs'
            __fish_complete_directories (commandline -ct)
        case '@files'
            __fish_complete_path (commandline -ct)
        case '*'
            for choice in $choices
                printf '%s\n' "$choice"
            end
    end
end
complete -c eirene -f -a '(__eirene_complete)'
