# Safe Clipvaz uninstall & Windows registry restore helper (`P5-02` / `NFR-11` / `NEG-10` / `NEG-50`).
# Default mode is read-only preview (`-Apply` required to mutate registry or remove files).
# Never deletes user clipboard history unless `-RemoveData` is explicitly supplied.
param(
    [switch]$Apply,
    [switch]$RemoveData
)
$ErrorActionPreference = "Stop"

$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$expKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"
if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
    throw "LOCALAPPDATA environment variable is not set."
}
$dataDir = Join-Path $env:LOCALAPPDATA "Clipvaz"

$runVal = (Get-ItemProperty -Path $runKey -Name "Clipvaz" -ErrorAction SilentlyContinue).Clipvaz
if ($null -ne $runVal) {
    if ($Apply) {
        Remove-ItemProperty -Path $runKey -Name "Clipvaz" -ErrorAction Stop
        Write-Output "Removed HKCU Run\\Clipvaz"
    } else {
        Write-Output "[DRY-RUN] Would remove HKCU Run\\Clipvaz ($runVal)"
    }
} else {
    Write-Output "HKCU Run\\Clipvaz not present"
}

$disabled = (Get-ItemProperty -Path $expKey -Name "DisabledHotkeys" -ErrorAction SilentlyContinue).DisabledHotkeys
if ($null -ne $disabled -and $disabled -match '[Vv]') {
    $next = ($disabled.ToCharArray() | Where-Object { $_ -ne 'V' -and $_ -ne 'v' }) -join ''
    if ($Apply) {
        if ([string]::IsNullOrEmpty($next)) {
            Remove-ItemProperty -Path $expKey -Name "DisabledHotkeys" -ErrorAction Stop
            Write-Output "Cleared Explorer\\Advanced\\DisabledHotkeys (was '$disabled')"
        } else {
            Set-ItemProperty -Path $expKey -Name "DisabledHotkeys" -Value $next -Type String -ErrorAction Stop
            Write-Output "Restored Explorer\\Advanced\\DisabledHotkeys: '$disabled' -> '$next'"
        }
    } else {
        Write-Output "[DRY-RUN] Would restore DisabledHotkeys: '$disabled' -> '$next'"
    }
} else {
    Write-Output "Win+V override not present in DisabledHotkeys"
}

if ($RemoveData -and (Test-Path $dataDir)) {
    if ($Apply) {
        $running = Get-Process -Name "clipvaz-daemon", "clipvaz-ui" -ErrorAction SilentlyContinue
        if ($running) {
            $names = ($running | Select-Object -ExpandProperty ProcessName -Unique) -join ", "
            throw "Clipvaz is still running ($names). Exit Clipvaz before running with -Apply -RemoveData to avoid partial deletion."
        }
        Remove-Item -Recurse -Force $dataDir
        Write-Output "Removed user data directory: $dataDir"
    } else {
        Write-Output "[DRY-RUN] Would remove user data directory: $dataDir"
    }
} elseif (Test-Path $dataDir) {
    Write-Output "Preserving user data directory: $dataDir (pass -RemoveData to delete)"
}
