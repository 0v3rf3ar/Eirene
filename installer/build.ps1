param(
    [Parameter(Mandatory)][string]$Binary,
    [Parameter(Mandatory)][ValidateSet('amd64','arm64')][string]$Arch,
    [Parameter(Mandatory)][string]$Version,
    [string]$OutputDir = 'release',
    [switch]$TestRollback
)
$ErrorActionPreference = 'Stop'
$env:DOTNET_ROLL_FORWARD = 'Major'
if ($Version -notmatch '^(\d+\.\d+\.\d+)(?:[-+].*)?$') { throw 'Expected a semantic version' }
$core = $Matches[1]
$platform = if ($Arch -eq 'amd64') { 'x64' } else { 'arm64' }
$art = New-Item -ItemType Directory -Force "target/msi-$Arch"
$binaryPath = (Resolve-Path $Binary).Path
$out = Join-Path $OutputDir "eirene-Windows-$Arch-$Version.msi"
$defines = @()
if ($TestRollback) {
    if (!$env:RUNNER_TEMP -or $Version -ne '0.0.1') { throw 'Rollback injection is only for the CI fixture' }
    $defines = @('-d', 'TestRollback=1')
}
New-Item -ItemType Directory -Force $OutputDir | Out-Null
$wix = Join-Path $art.FullName 'wix.exe'
if (!(Test-Path $wix)) {
    dotnet tool install wix --version 4.0.6 --tool-path $art.FullName
    if ($LASTEXITCODE) { throw 'WiX installation failed' }
}
& $wix extension add -g WixToolset.UI.wixext/4.0.6
if ($LASTEXITCODE) { throw 'WiX UI installation failed' }

Add-Type -AssemblyName System.Drawing
function Write-Panel([string]$Name, [int]$Width, [int]$Height, [string]$Artwork) {
    $bmp = [Drawing.Bitmap]::new($Width, $Height, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $image = [Drawing.Image]::FromFile((Resolve-Path "installer/$Artwork.png").Path)
    try {
        $g.Clear([Drawing.Color]::White)
        $g.InterpolationMode = 'HighQualityBicubic'
        $g.SmoothingMode = 'AntiAlias'
        if ($Name -eq 'Dialog') {
            # Keep the right side white for the native installer controls.
            $panel = [Drawing.Rectangle]::new(0,0,320,$Height)
            $g.SetClip($panel)
            $g.FillRectangle([Drawing.Brushes]::AliceBlue,$panel)
            $g.FillEllipse([Drawing.Brushes]::LightSteelBlue,-70,135,460,460)
            $font = [Drawing.Font]::new('Segoe UI',41,[Drawing.FontStyle]::Bold,[Drawing.GraphicsUnit]::Pixel)
            $g.DrawString('Eirene',$font,[Drawing.Brushes]::MidnightBlue,91,22)
            $font.Dispose()
            $g.DrawImage($image,[Drawing.Rectangle]::new(-42,88,390,520))
        } else {
            # Show the laptop and face in the shallow progress banner.
            $g.FillEllipse([Drawing.Brushes]::AliceBlue,803,-20,180,180)
            $g.DrawImage($image,[Drawing.Rectangle]::new(809,2,168,224))
        }
        $bmp.Save((Join-Path $art.FullName "$Name.bmp"),[Drawing.Imaging.ImageFormat]::Bmp)
    } finally {
        $image.Dispose()
        $g.Dispose()
        $bmp.Dispose()
    }
}
Write-Panel Dialog 986 624 phone
Write-Panel Banner 986 116 laptop
$text = (Get-Content LICENSE -Raw).Replace('\','\\').Replace('{','\{').Replace('}','\}').Replace("`n","\par`n")
Set-Content (Join-Path $art.FullName 'License.rtf') ('{\rtf1\ansi\fs18 ' + $text + '}') -Encoding ascii
& $wix build installer/Eirene.wxs @defines -arch $platform -ext WixToolset.UI.wixext/4.0.6 -d "Version=$core" -d "Binary=$binaryPath" -d "Art=$($art.FullName)" -intermediateFolder $art.FullName -out $out
if ($LASTEXITCODE) { throw 'MSI build failed' }
