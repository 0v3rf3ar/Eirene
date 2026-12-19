_eirene_complete() {
    local cur="${COMP_WORDS[COMP_CWORD]}" item mode
    COMPREPLY=()
    while IFS= read -r item; do
        case "$item" in
            @files|@dirs)
                mode=-f
                [[ "$item" == @dirs ]] && mode=-d
                type compopt >/dev/null 2>&1 && compopt -o filenames
                while IFS= read -r item; do COMPREPLY+=("$item"); done < <(compgen "$mode" -- "$cur")
                ;;
            "$cur"*) COMPREPLY+=("$item") ;;
        esac
    done < <(command eirene __complete "${COMP_WORDS[@]:1:COMP_CWORD-1}")
}
complete -F _eirene_complete eirene eirene.exe
