# Embedded by the Windows executable. Keep the helpers callable independently
# so the lock, retry and checksum paths can be exercised without opening dialogs.
$ErrorActionPreference = 'Stop'

function Test-AppBusy($Target) {
    if (Get-Process -Name eirene -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Target }) { return $true }
    if (!(Test-Path -LiteralPath $Target)) { return $false }
    try {
        # Opening without truncation also catches locks held by other programs.
        [IO.File]::Open($Target, 'Open', 'ReadWrite', 'None').Dispose()
        return $false
    } catch [IO.IOException] {
        return $true
    }
}

function Confirm-Retry($Message) {
    return [Windows.Forms.MessageBox]::Show($Message, 'Eirene Setup', 'RetryCancel', 'Information') -eq 'Retry'
}

function Start-Msi($Action, $Package, $Log, [switch]$Quiet) {
    $ui = if ($Quiet) { '/qn' } else { '' }
    $process = Start-Process -FilePath "$env:SystemRoot\System32\msiexec.exe" -ArgumentList "$Action `"$Package`" $ui /norestart /L*v `"$Log`"" -Wait -PassThru
    return $process.ExitCode
}

function Invoke-Maintenance($Target, $Action, $Package, $Hash, [switch]$Quiet) {
    while ($true) {
        # Allow the invoking CLI, or a short-lived file scanner, to finish.
        for ($i = 0; $i -lt 8 -and (Test-AppBusy $Target); $i++) {
            Start-Sleep -Milliseconds 250
        }
        if (Test-AppBusy $Target) {
            if (!(Confirm-Retry 'Eirene is still in use. Save your work and exit Eirene in all terminals. Click Retry to continue.')) { return 1602 }
            continue
        }
        $log = Join-Path ([IO.Path]::GetTempPath()) ('eirene-setup-' + [guid]::NewGuid() + '.log')
        # A long wait can separate the download from installation. Recheck
        # the file and deny writes and deletion while msiexec reads it.
        $stream = $null
        try {
            if ($Action -eq '/i') {
                $stream = [IO.File]::OpenRead($Package)
                if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne $Hash) {
                    throw 'The downloaded installer changed. Run eirene update again.'
                }
            }
            $code = Start-Msi $Action $Package $log -Quiet:$Quiet
        } finally {
            if ($stream) { $stream.Dispose() }
        }
        if ($code -eq 1618) {
            if (!(Confirm-Retry 'Another installation is running. Wait for it to finish, then click Retry.')) { return 1602 }
        } elseif ($code -in 0,1602,3010) {
            return $code
        } else {
            throw "Windows Installer returned $code. See $log"
        }
    }
}

function Start-EireneMaintenance {
    $target = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Programs\eirene\eirene.exe'
    $msi = $env:EIRENE_SETUP_MSI
    $mutex = [Threading.Mutex]::new($false, 'Local\Eirene.WindowsSetup')
    try {
        Add-Type -AssemblyName System.Windows.Forms
        try { $owner = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $owner = $true }
        if (!$owner) { throw 'Eirene Setup is already running. Complete or cancel it first.' }
        if ($msi) {
            $action = '/i'
            $package = $msi
        } else {
            $action = '/x'
            $product = (Get-ItemProperty 'HKCU:\Software\Eirene' -Name ProductCode -ErrorAction SilentlyContinue).ProductCode
            if (!$product) { throw 'No Eirene MSI installation was found for this account.' }
            $package = ([guid]$product).ToString('B')
        }
        # The parent can now exit and release the executable.
        [Console]::WriteLine('READY')
        $ready = $true
        $result = Invoke-Maintenance $target $action $package $env:EIRENE_SETUP_HASH
        if ($result -eq 3010) {
            [void][Windows.Forms.MessageBox]::Show('Restart Windows to finish setup.', 'Eirene Setup')
        }
    } catch {
        if (!$ready) { [Console]::WriteLine($_.Exception.Message); return }
        [void][Windows.Forms.MessageBox]::Show($_.Exception.Message, 'Eirene Setup', 'OK', 'Error')
    } finally {
        if ($owner) { $mutex.ReleaseMutex() }
        $mutex.Dispose()
        if ($ready -and $msi) {
            Remove-Item -LiteralPath $msi -Force -ErrorAction SilentlyContinue
            try { [IO.Directory]::Delete([IO.Path]::GetDirectoryName($msi)) } catch [IO.IOException] {}
        }
    }
}
