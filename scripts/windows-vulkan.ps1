# Build-time tools only. The packaged executable probes the user's Vulkan driver.
$ErrorActionPreference = 'Stop'
$version = '1.4.370.0'
$sdk = "C:\VulkanSDK\$version"
$installer = Join-Path $env:RUNNER_TEMP 'vulkan-sdk.exe'
$url = "https://sdk.lunarg.com/sdk/download/$version/windows/vulkansdk-windows-X64-$version.exe"
curl.exe -fsSL --retry 3 -o $installer $url
if ($LASTEXITCODE -or (Get-FileHash $installer).Hash -ne '05B984F7279C82B5E4CEE9DB326ADE1F759230FA07A37F5F1F486F158F3A4102') {
    throw 'Vulkan SDK download or verification failed'
}
$setup = Start-Process -FilePath $installer -WindowStyle Hidden -Wait -PassThru -ArgumentList @(
    '--root', $sdk, '--default-answer', '--confirm-command', '--accept-licenses',
    'install', 'com.lunarg.vulkan.core'
)
if ($setup.ExitCode -or !(Test-Path "$sdk\Bin\glslc.exe")) {
    throw 'Vulkan SDK installation failed'
}
"VULKAN_SDK=$sdk" | Out-File $env:GITHUB_ENV -Encoding utf8 -Append
"$sdk\Bin" | Out-File $env:GITHUB_PATH -Encoding utf8 -Append
