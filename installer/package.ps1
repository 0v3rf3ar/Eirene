# Build an installer and portable ZIP from the current checkout without a tag.
$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Could not read the Cargo version' }
$version = ($metadata.packages | Where-Object name -eq 'eirene').version
if (!$version) { throw 'Missing eirene package' }
$hostTriple = ((rustc -vV | Select-String '^host: ').Line -split ' ')[1]
$arch = switch ($hostTriple) {
    'x86_64-pc-windows-msvc' { 'amd64' }
    'aarch64-pc-windows-msvc' { 'arm64' }
    default { throw "Use the Windows MSVC toolchain. Found $hostTriple" }
}

cargo build --locked --release --target $hostTriple
if ($LASTEXITCODE) { throw 'Windows build failed' }
$binary = "target/$hostTriple/release/eirene.exe"
$out = "target/packages/Windows-$arch/$version"
$stem = "eirene-Windows-$arch-$version"
./installer/build.ps1 -Binary $binary -Arch $arch -Version $version -OutputDir $out
Compress-Archive -LiteralPath $binary -DestinationPath "$out/$stem.zip" -Force
$hashes = foreach ($ext in 'msi','zip') {
    $file = "$stem.$ext"
    $hash = (Get-FileHash -LiteralPath "$out/$file" -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $file"
}
Set-Content -LiteralPath "$out/SHA256SUMS" -Value $hashes -Encoding ascii
Write-Host "Packages saved in $out"
