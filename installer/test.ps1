# Only run on a clean Windows CI machine. Release jobs supply the exact MSI
# and executable from the artifacts that will be published.
param(
    [Parameter(Mandatory)][ValidateSet('amd64','arm64')][string]$Arch,
    [string]$Binary = 'target/debug/eirene.exe',
    [string]$Candidate
)
$ErrorActionPreference = 'Stop'
if (!$env:RUNNER_TEMP) { throw 'MSI tests require a disposable Windows runner' }
$app = Join-Path $env:LOCALAPPDATA 'Programs\eirene\eirene.exe'
$menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Eirene'
$key = 'HKCU:\Software\Eirene'
if ((Test-Path $app) -or (Test-Path $menu) -or (Test-Path $key)) { throw 'MSI tests require a clean runner' }

# Exercise the packaged startup handshake without opening any dialogs.
& $Binary uninstall 2>&1 | Out-String -OutVariable response | Write-Host
if ($LASTEXITCODE -eq 0 -or $response -notmatch 'No Eirene MSI installation') {
    throw 'The Windows helper did not report the missing installation'
}

$fixture = New-Item -ItemType Directory (Join-Path $env:RUNNER_TEMP "Eirene's MSI tests")
$source = Join-Path $fixture.FullName 'previous.rs'
$previous = Join-Path $fixture.FullName 'previous.exe'
Set-Content $source 'fn main() { println!("previous version"); }' -Encoding ascii
rustc $source -o $previous
if ($LASTEXITCODE) { throw 'Could not build previous executable' }
./installer/build.ps1 -Binary $previous -Arch $Arch -Version 0.0.0 -OutputDir $fixture.FullName
$baseline = Join-Path $fixture.FullName "eirene-Windows-$Arch-0.0.0.msi"
./installer/build.ps1 -Binary $previous -Arch $Arch -Version 0.0.1 -OutputDir $fixture.FullName -TestRollback
$broken = Join-Path $fixture.FullName "eirene-Windows-$Arch-0.0.1.msi"
if (!$Candidate) {
    ./installer/build.ps1 -Binary $Binary -Arch $Arch -Version 0.1.1 -OutputDir $fixture.FullName
    $Candidate = Join-Path $fixture.FullName "eirene-Windows-$Arch-0.1.1.msi"
}
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$shell = New-Object -ComObject WScript.Shell
$links = @{'Eirene'=''; 'Update Eirene'='--setup-update'; 'Uninstall Eirene'='uninstall'}
function Assert-Installation($Expected) {
    if ((Get-FileHash -LiteralPath $app).Hash -ne (Get-FileHash -LiteralPath $Expected).Hash) {
        throw 'Installed binary does not match the expected version'
    }
    foreach ($name in $links.Keys) {
        $shortcut = $shell.CreateShortcut((Join-Path $menu "$name.lnk"))
        if ($shortcut.TargetPath -ne $app -or $shortcut.Arguments -ne $links[$name]) { throw "Invalid shortcut $name" }
    }
    & $app --version
    if ($LASTEXITCODE) { throw 'Installed binary failed' }
    $entries = [Environment]::GetEnvironmentVariable('Path','User') -split ';' | Where-Object { $_.TrimEnd('\') -eq (Split-Path $app) }
    if (@($entries).Count -ne 1) { throw 'Expected a single PATH entry' }
}
. "$PSScriptRoot/maintenance.ps1"
function Confirm-Retry($Message) { throw "Unexpected setup prompt: $Message" }
function Install-Package($Path) {
    $hash = (Get-FileHash -LiteralPath $Path).Hash
    if ((Invoke-Maintenance $app /i $Path $hash -Quiet) -ne 0) { throw 'Unexpected MSI result' }
}

Install-Package $baseline
Assert-Installation $previous
$code = Get-ItemPropertyValue $key ProductCode
if (!$code) { throw 'Missing MSI registration' }

# Abort inside the MSI transaction after the old product was removed.
try {
    Install-Package $broken
    throw 'Expected a failed upgrade'
} catch {
    if ($_.Exception.Message -notmatch 'returned 1603\. See (.+\.log)$') { throw }
    $log = $Matches[1]
    if (!(Select-String -LiteralPath $log -Pattern 'Eirene rollback fixture' -Quiet)) { throw 'Wrong failure during rollback test' }
}
if ((Get-ItemPropertyValue $key ProductCode) -ne $code) { throw 'Rollback lost product registration' }
Assert-Installation $previous

Install-Package $Candidate
Assert-Installation $Binary
$newCode = Get-ItemPropertyValue $key ProductCode
if (!$newCode -or $newCode -eq $code) { throw 'Upgrade did not replace the previous product' }
if ((Invoke-Maintenance $app /x $newCode -Quiet) -ne 0) { throw 'Uninstall failed' }
if ((Test-Path $app) -or (Get-ItemProperty $key -Name ProductCode -ErrorAction SilentlyContinue)) { throw 'Uninstall incomplete' }
if (Test-Path $menu) { throw 'Start menu folder was not removed' }
if ([Environment]::GetEnvironmentVariable('Path','User') -like "*$(Split-Path $app)*") { throw 'PATH entry was not removed' }
