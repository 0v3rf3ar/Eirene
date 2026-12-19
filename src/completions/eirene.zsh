_eirene_complete() {
    local -a choices before
    (( CURRENT > 2 )) && before=("${words[@]:1:$((CURRENT-2))}")
    choices=("${(@f)$(command eirene __complete "${before[@]}")}")
    case "$choices[1]" in
        @files) _files ;;
        @dirs) _files -/ ;;
        *) compadd -- "${choices[@]}" ;;
    esac
}
if (( ! $+functions[compdef] )); then
    autoload -Uz compinit && compinit
fi
compdef _eirene_complete eirene eirene.exe
