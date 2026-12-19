Register-ArgumentCompleter -Native -CommandName eirene,eirene.exe -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    $before = @()
    foreach ($element in ($commandAst.CommandElements | Select-Object -Skip 1)) {
        if ($element.Extent.EndOffset -ge $cursorPosition) { break }
        $before += $element.Extent.Text
    }
    $items = @(& eirene __complete @before)
    if ($items -contains '@files' -or $items -contains '@dirs') {
        [System.Management.Automation.CompletionCompleters]::CompleteFilename($wordToComplete) |
            Where-Object { $items -contains '@files' -or $_.ResultType -eq 'ProviderContainer' }
        return
    }
    foreach ($item in $items) {
        if ($item.StartsWith([string]$wordToComplete, [StringComparison]::OrdinalIgnoreCase)) {
            [System.Management.Automation.CompletionResult]::new($item, $item, 'ParameterValue', $item)
        }
    }
}
