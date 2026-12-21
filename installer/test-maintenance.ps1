$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/maintenance.ps1"
$root = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) ("Eirene's update " + [guid]::NewGuid()))
$target = Join-Path $root.FullName 'eirene.exe'
$package = Join-Path $root.FullName 'eirene.msi'
Set-Content -LiteralPath $target 'previous'
Set-Content -LiteralPath $package 'verified'
$expected = (Get-FileHash -LiteralPath $package).Hash
$script:attempts = 0
$script:retries = 0
function Confirm-Retry($Message) {
    $script:retries++
    if ($script:retries -gt 2) { throw 'Unexpected retry loop' }
    return $Message -like 'Another installation*'
}
function Start-Msi($Action, $Package, $Log) {
    $script:attempts++
    if ($script:attempts -eq 1) { return 1618 }
    return $script:status
}
try {
    $lock = [IO.File]::OpenRead($target)
    try {
        if ((Invoke-Maintenance $target /i $package $expected) -ne 1602 -or $attempts) { throw 'Installer ran while locked' }
    } finally { $lock.Dispose() }
    $script:status = 0
    if ((Invoke-Maintenance $target /i $package $expected) -ne 0 -or $attempts -ne 2 -or $retries -ne 2) { throw 'Retry failed' }
    Set-Content -LiteralPath $package 'corrupt'
    try {
        Invoke-Maintenance $target /i $package $expected
        throw 'Accepted modified package'
    } catch { if ($_.Exception.Message -notlike '*installer changed*') { throw } }
    if ($attempts -ne 2) { throw 'Modified package reached MSI' }
    $script:status = 3010
    if ((Invoke-Maintenance $target /x '{00000000-0000-0000-0000-000000000001}') -ne 3010) { throw 'Restart result lost' }
    $script:status = 1603
    try {
        Invoke-Maintenance $target /x '{00000000-0000-0000-0000-000000000001}'
        throw 'Failure ignored'
    } catch { if ($_.Exception.Message -notlike '*1603*.log*') { throw } }
    if ((Get-Content -LiteralPath $target) -ne 'previous') { throw 'Existing file was changed' }
    Write-Host 'Passed file lock, cancellation, busy retry, corrupt package, reboot and fatal error tests.'
} finally { Remove-Item -LiteralPath $root.FullName -Recurse -Force }
