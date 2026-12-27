<#
.SYNOPSIS
    Shadow-copy dev supervisor for Clipvaz (Windows).

.DESCRIPTION
    Builds clipvaz-daemon and clipvaz-ui into target/debug (or target/release),
    copies the binaries into an isolated generation folder under target/dev-run/,
    and runs them from there. Because target/debug/*.exe is never locked by a
    running process, `cargo build` and `cargo test` succeed while the app stays
    alive. Running processes are only swapped gracefully AFTER a build succeeds.

.EXAMPLE
    .\scripts\dev.ps1
    Build once, launch daemon + UI, and press R to rebuild & swap on demand.

.EXAMPLE
    .\scripts\dev.ps1 -Watch
    Auto-rebuild & swap whenever files under apps/ or crates/ change.
    Changes limited to apps/clipvaz-ui only restart the UI, keeping the daemon alive.

.EXAMPLE
    .\scripts\dev.ps1 -Release -Watch
    Run the same workflow against release builds.
#>
[CmdletBinding()]
param(
    [switch]$Watch,
    [switch]$Release,
    [switch]$DaemonOnly,
    [switch]$UiOnly,
    [switch]$NoInitialBuild,
    [string]$Instance = "v1",
    [string]$DbPath = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($DaemonOnly -and $UiOnly) {
    throw "Cannot specify both -DaemonOnly and -UiOnly."
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Profile = if ($Release) { "release" } else { "debug" }
$TargetBinDir = Join-Path $RepoRoot (Join-Path "target" $Profile)
$SafeInstance = ($Instance -replace '[^a-zA-Z0-9._-]', '_')
$ShadowRoot = Join-Path (Join-Path $RepoRoot "target\dev-run") $SafeInstance
New-Item -ItemType Directory -Force -Path $ShadowRoot | Out-Null

$ManageDaemon = -not $UiOnly
$ManageUi = -not $DaemonOnly

$script:DaemonProc = $null
$script:DaemonExe = $null
$script:DaemonLogs = @()

$script:UiProc = $null
$script:UiExe = $null
$script:UiLogs = @()

$script:BrokenReason = $null
$script:SpinnerFrames = @("|", "/", "-", "\")
$script:SpinnerIdx = 0
$script:SpinnerActive = $false
$script:LastSpinnerLen = 0
$script:DaemonExitNotified = $false
$script:UiExitNotified = $false
$script:DaemonRestartCount = 0
$script:DaemonRestartWindowStart = [DateTime]::UtcNow

function Clear-SpinnerLine {
    if ($script:SpinnerActive) {
        $pad = " " * $script:LastSpinnerLen
        Write-Host ("`r$pad`r") -NoNewline
        $script:SpinnerActive = $false
    }
}

function Render-SpinnerLine {
    if (-not $script:BrokenReason) { return }
    if ([Console]::IsOutputRedirected) { return }
    $frame = $script:SpinnerFrames[$script:SpinnerIdx % $script:SpinnerFrames.Length]
    $script:SpinnerIdx++
    $hint = if ($Watch) { "save to auto-recover or press [R]" } else { "press [R] to retry" }
    $text = "[dev] $frame Waiting ($($script:BrokenReason)) -- keep coding, $hint"
    $padLen = [Math]::Max(0, $script:LastSpinnerLen - $text.Length)
    $pad = " " * $padLen
    Write-Host ("`r$text$pad") -NoNewline -ForegroundColor Yellow
    $script:LastSpinnerLen = $text.Length
    $script:SpinnerActive = $true
}

function Write-Info([string]$Msg) {
    Clear-SpinnerLine
    Write-Host "[dev] $Msg" -ForegroundColor Cyan
}

function Write-Ok([string]$Msg) {
    Clear-SpinnerLine
    Write-Host "[dev] $Msg" -ForegroundColor Green
}

function Write-Warn([string]$Msg) {
    Clear-SpinnerLine
    Write-Host "[dev] $Msg" -ForegroundColor Yellow
}

function Write-Err([string]$Msg) {
    Clear-SpinnerLine
    Write-Host "[dev] $Msg" -ForegroundColor Red
}

function New-LogTracker([string]$Path, [string]$Prefix, [string]$Color) {
    return [pscustomobject]@{
        Path   = $Path
        Prefix = $Prefix
        Color  = $Color
        Offset = [long]0
    }
}

function Drain-LogTrackers([array]$Trackers) {
    foreach ($t in $Trackers) {
        if (-not (Test-Path -LiteralPath $t.Path)) { continue }
        try {
            $fs = [System.IO.File]::Open(
                $t.Path,
                [System.IO.FileMode]::Open,
                [System.IO.FileAccess]::Read,
                [System.IO.FileShare]::ReadWrite
            )
            try {
                if ($fs.Length -le $t.Offset) { continue }
                $fs.Seek($t.Offset, [System.IO.SeekOrigin]::Begin) | Out-Null
                $reader = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8, $true, 4096, $true)
                $chunk = $reader.ReadToEnd()
                $t.Offset = $fs.Position
                if ($chunk) {
                    foreach ($line in ($chunk -split "`r?`n")) {
                        if ($line.Length -gt 0) {
                            Clear-SpinnerLine
                            Write-Host "$($t.Prefix) $line" -ForegroundColor $t.Color
                        }
                    }
                }
            } finally {
                $fs.Dispose()
            }
        } catch {
            # Ignore transient read contention; next tick will catch up.
        }
    }
}

function Drain-AllLogs {
    Drain-LogTrackers $script:DaemonLogs
    Drain-LogTrackers $script:UiLogs
}

function Invoke-CargoBuild([string[]]$Packages) {
    $args = @("build")
    if ($Release) { $args += "--release" }
    foreach ($pkg in $Packages) {
        $args += @("-p", $pkg)
    }

    Write-Info ("Running: cargo " + ($args -join " "))
    Push-Location $RepoRoot
    try {
        & cargo @args
        return ($LASTEXITCODE -eq 0)
    } finally {
        Pop-Location
    }
}

function Format-ProcessArgs([string[]]$Items) {
    return @($Items | ForEach-Object {
        if ($_ -match '[\s"]') {
            '"' + ($_ -replace '"', '\"') + '"'
        } else {
            $_
        }
    })
}

function Cleanup-OldGenerations {
    if (-not (Test-Path -LiteralPath $ShadowRoot)) { return }
    $activeDirs = @()
    if ($script:DaemonExe) { $activeDirs += (Split-Path -Parent $script:DaemonExe) }
    if ($script:UiExe) { $activeDirs += (Split-Path -Parent $script:UiExe) }

    $prefixes = @()
    if ($ManageDaemon) { $prefixes += "gen-clipvaz-daemon-" }
    if ($ManageUi) { $prefixes += "gen-clipvaz-ui-" }

    Get-ChildItem -LiteralPath $ShadowRoot -Directory -Filter "gen-*" -ErrorAction SilentlyContinue | ForEach-Object {
        $name = $_.Name
        $owned = $false
        foreach ($pfx in $prefixes) {
            if ($name.StartsWith($pfx, [System.StringComparison]::OrdinalIgnoreCase)) {
                $owned = $true
                break
            }
        }
        if ($owned -and ($activeDirs -notcontains $_.FullName)) {
            Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Stage-Binary([string]$Name) {
    $srcExe = Join-Path $TargetBinDir "$Name.exe"
    if (-not (Test-Path -LiteralPath $srcExe)) {
        Write-Err "Built binary not found: $srcExe"
        return $null
    }

    $stamp = (Get-Date).ToString("yyyyMMdd-HHmmss-fff")
    $genDir = Join-Path $ShadowRoot "gen-$Name-$stamp"
    New-Item -ItemType Directory -Force -Path $genDir | Out-Null

    $dstExe = Join-Path $genDir "$Name.exe"
    Copy-Item -LiteralPath $srcExe -Destination $dstExe -Force

    if ($Name -eq "clipvaz-daemon") {
        $mlExe = Join-Path $TargetBinDir "clipvaz-ml.exe"
        if (Test-Path -LiteralPath $mlExe) {
            Copy-Item -LiteralPath $mlExe -Destination (Join-Path $genDir "clipvaz-ml.exe") -Force
        }
        $uiExe = Join-Path $TargetBinDir "clipvaz-ui.exe"
        if (Test-Path -LiteralPath $uiExe) {
            Copy-Item -LiteralPath $uiExe -Destination (Join-Path $genDir "clipvaz-ui.exe") -Force
        }
        Get-ChildItem -LiteralPath $TargetBinDir -Filter "onnxruntime*.dll" -ErrorAction SilentlyContinue | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $genDir $_.Name) -Force -ErrorAction SilentlyContinue
        }
    }

    $srcPdb = Join-Path $TargetBinDir ($Name.Replace("-", "_") + ".pdb")
    if (Test-Path -LiteralPath $srcPdb) {
        Copy-Item -LiteralPath $srcPdb -Destination (Join-Path $genDir (Split-Path -Leaf $srcPdb)) -Force -ErrorAction SilentlyContinue
    }
    return $dstExe
}

function Stop-DaemonGracefully {
    if ($null -eq $script:DaemonProc) { return }
    try {
        if (-not $script:DaemonProc.HasExited) {
            if ($script:DaemonExe -and (Test-Path -LiteralPath $script:DaemonExe)) {
                & $script:DaemonExe --stop --instance $Instance 2>$null | Out-Null
            }
            if (-not $script:DaemonProc.WaitForExit(3000)) {
                Write-Warn "Daemon did not exit within 3s; terminating."
                $script:DaemonProc.Kill()
                $script:DaemonProc.WaitForExit(1500) | Out-Null
            }
        }
    } catch {
        # Process may have already exited.
    } finally {
        Drain-LogTrackers $script:DaemonLogs
        $script:DaemonProc = $null
    }
}

function Stop-UiGracefully {
    if ($null -eq $script:UiProc) { return }
    try {
        if (-not $script:UiProc.HasExited) {
            $null = $script:UiProc.CloseMainWindow()
            if (-not $script:UiProc.WaitForExit(1500)) {
                $script:UiProc.Kill()
                $script:UiProc.WaitForExit(1500) | Out-Null
            }
        }
    } catch {
        # Process may have already exited.
    } finally {
        Drain-LogTrackers $script:UiLogs
        $script:UiProc = $null
    }
}

function Start-DaemonShadow {
    $exe = Stage-Binary "clipvaz-daemon"
    if (-not $exe) { return $false }
    $genDir = Split-Path -Parent $exe

    # Gracefully stop any pre-existing external daemon on the same instance key
    # and wait (bounded 3s) for it to exit so this dev supervisor owns the lifecycle cleanly.
    & $exe --stop --instance $Instance 2>$null | Out-Null
    $instancePattern = '(?:^|\s)--instance\s+"?' + [Regex]::Escape($Instance) + '"?(?:\s|$)'
    $stopDeadline = [DateTime]::UtcNow.AddSeconds(3)
    while ([DateTime]::UtcNow -lt $stopDeadline) {
        $existing = Get-CimInstance Win32_Process -Filter "Name = 'clipvaz-daemon.exe'" -ErrorAction SilentlyContinue |
            Where-Object { $_.CommandLine -and $_.CommandLine -match $instancePattern -and $_.CommandLine -notmatch '--stop' }
        if (-not $existing) { break }
        Start-Sleep -Milliseconds 50
    }

    $outLog = Join-Path $genDir "daemon.out.log"
    $errLog = Join-Path $genDir "daemon.err.log"

    $procArgs = @("--instance", $Instance)
    if ($DbPath) {
        $procArgs += @("--db", $DbPath)
    }

    $script:DaemonExe = $exe
    $script:DaemonExitNotified = $false
    $script:DaemonLogs = @(
        (New-LogTracker $outLog "[daemon]" "Gray"),
        (New-LogTracker $errLog "[daemon]" "DarkCyan")
    )
    $procArgs = Format-ProcessArgs $procArgs
    $script:DaemonProc = Start-Process -FilePath $exe -ArgumentList $procArgs `
        -WorkingDirectory $RepoRoot -NoNewWindow -PassThru `
        -RedirectStandardOutput $outLog -RedirectStandardError $errLog

    # Poll briefly (up to 300ms) so immediate startup failures surface fast without a blind fixed sleep.
    $readyDeadline = [DateTime]::UtcNow.AddMilliseconds(300)
    while (-not $script:DaemonProc.HasExited -and [DateTime]::UtcNow -lt $readyDeadline) {
        Start-Sleep -Milliseconds 50
    }
    Drain-LogTrackers $script:DaemonLogs

    if ($script:DaemonProc.HasExited) {
        $script:DaemonExitNotified = $true
        Write-Err "clipvaz-daemon exited immediately (code $($script:DaemonProc.ExitCode))."
        return $false
    }
    Write-Ok "clipvaz-daemon running (PID $($script:DaemonProc.Id), instance=$Instance)."
    return $true
}

function Start-UiShadow {
    $exe = Stage-Binary "clipvaz-ui"
    if (-not $exe) { return $false }
    $genDir = Split-Path -Parent $exe
    $outLog = Join-Path $genDir "ui.out.log"
    $errLog = Join-Path $genDir "ui.err.log"

    $procArgs = @("--instance", $Instance)

    $script:UiExe = $exe
    $script:UiExitNotified = $false
    $script:UiLogs = @(
        (New-LogTracker $outLog "[ui]" "White"),
        (New-LogTracker $errLog "[ui]" "Yellow")
    )
    $procArgs = Format-ProcessArgs $procArgs
    $script:UiProc = Start-Process -FilePath $exe -ArgumentList $procArgs `
        -WorkingDirectory $RepoRoot -NoNewWindow -PassThru `
        -RedirectStandardOutput $outLog -RedirectStandardError $errLog

    Start-Sleep -Milliseconds 150
    Drain-LogTrackers $script:UiLogs

    if ($script:UiProc.HasExited) {
        $script:UiExitNotified = $true
        Write-Err "clipvaz-ui exited immediately (code $($script:UiProc.ExitCode))."
        return $false
    }
    Write-Ok "clipvaz-ui running (PID $($script:UiProc.Id), instance=$Instance)."
    return $true
}

function Swap-Targets([bool]$RebuildDaemon, [bool]$RebuildUi, [bool]$SkipBuild = $false) {
    $pkgs = @()
    if ($RebuildDaemon) { $pkgs += @("clipvaz-daemon", "clipvaz-ml") }
    if ($RebuildUi) { $pkgs += "clipvaz-ui" }
    if ($pkgs.Count -eq 0) { return }

    try {
        if (-not $SkipBuild) {
            $ok = Invoke-CargoBuild $pkgs
            if (-not $ok) {
                Write-Err "Build failed. Keeping existing running processes untouched."
                $script:BrokenReason = "compile error"
                return
            }
        }

        $allStarted = $true
        if ($RebuildDaemon) {
            Write-Info "Swapping clipvaz-daemon..."
            Stop-DaemonGracefully
            if (-not (Start-DaemonShadow)) { $allStarted = $false }
        }
        if ($RebuildUi) {
            Write-Info "Swapping clipvaz-ui..."
            Stop-UiGracefully
            if (-not (Start-UiShadow)) { $allStarted = $false }
        }

        if ($allStarted) {
            if ($script:BrokenReason) {
                Write-Ok "Recovered! Back to healthy state."
            }
            $script:BrokenReason = $null
        } else {
            $script:BrokenReason = "process failed to start"
        }

        Cleanup-OldGenerations
    } catch {
        Write-Err "Reload error (staying alive): $($_.Exception.Message)"
        $script:BrokenReason = "reload error"
    }
}

function Check-ManagedHealth {
    if ($ManageDaemon -and $null -ne $script:DaemonProc -and $script:DaemonProc.HasExited -and -not $script:DaemonExitNotified) {
        $script:DaemonExitNotified = $true
        Drain-LogTrackers $script:DaemonLogs
        $code = $script:DaemonProc.ExitCode

        $now = [DateTime]::UtcNow
        if (($now - $script:DaemonRestartWindowStart).TotalSeconds -gt 15) {
            $script:DaemonRestartWindowStart = $now
            $script:DaemonRestartCount = 0
        }

        if ($script:DaemonRestartCount -lt 3) {
            $script:DaemonRestartCount++
            Write-Warn "clipvaz-daemon exited unexpectedly (code $code). Auto-restarting ($($script:DaemonRestartCount)/3)..."
            Start-Sleep -Milliseconds 600
            if (Start-DaemonShadow) {
                Write-Ok "clipvaz-daemon auto-recovered."
                if ($script:BrokenReason -and $script:BrokenReason.StartsWith("daemon")) {
                    $script:BrokenReason = $null
                }
            } else {
                $script:BrokenReason = "daemon restart failed"
            }
        } else {
            Write-Warn "clipvaz-daemon crashed repeatedly (code $code). Pausing auto-restart while you fix it."
            $script:BrokenReason = "daemon crashed ($code)"
        }
    }
    if ($ManageUi -and $null -ne $script:UiProc -and $script:UiProc.HasExited -and -not $script:UiExitNotified) {
        $script:UiExitNotified = $true
        Drain-LogTrackers $script:UiLogs
        $code = $script:UiProc.ExitCode
        if ($code -ne 0) {
            Write-Warn "clipvaz-ui crashed (code $code). Staying alive while you fix it."
            $script:BrokenReason = "ui crashed ($code)"
        } else {
            Write-Info "clipvaz-ui exited (code 0). Press [U] or save a file to relaunch."
        }
    }
}

function Get-SourceSnapshot {
    $map = @{}
    $roots = @(
        (Join-Path $RepoRoot "apps"),
        (Join-Path $RepoRoot "crates")
    )
    foreach ($root in $roots) {
        if (-not (Test-Path -LiteralPath $root)) { continue }
        Get-ChildItem -LiteralPath $root -Recurse -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Extension -in @(".rs", ".toml") } |
            ForEach-Object {
                $map[$_.FullName] = $_.LastWriteTimeUtc.Ticks
            }
    }
    $rootCargo = Join-Path $RepoRoot "Cargo.toml"
    if (Test-Path -LiteralPath $rootCargo) {
        $map[$rootCargo] = (Get-Item -LiteralPath $rootCargo).LastWriteTimeUtc.Ticks
    }
    return $map
}

function Compare-Snapshots([hashtable]$Prev, [hashtable]$Next) {
    $changed = New-Object System.Collections.Generic.List[string]
    foreach ($k in $Next.Keys) {
        if (-not $Prev.ContainsKey($k) -or $Prev[$k] -ne $Next[$k]) {
            $changed.Add($k)
        }
    }
    foreach ($k in $Prev.Keys) {
        if (-not $Next.ContainsKey($k)) {
            $changed.Add($k)
        }
    }
    return $changed.ToArray()
}

function Resolve-RebuildScope([string[]]$ChangedPaths) {
    $uiPrefix = (Join-Path $RepoRoot "apps\clipvaz-ui") + "\"
    $daemonPrefix = (Join-Path $RepoRoot "apps\clipvaz-daemon") + "\"

    $needDaemon = $false
    $needUi = $false

    foreach ($p in $ChangedPaths) {
        if ($p.StartsWith($uiPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            $needUi = $true
        } elseif ($p.StartsWith($daemonPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            $needDaemon = $true
        } else {
            # Shared crates or workspace Cargo.toml changed -> rebuild both managed targets.
            $needDaemon = $true
            $needUi = $true
        }
    }

    return [pscustomobject]@{
        Daemon = ($needDaemon -and $ManageDaemon)
        Ui     = ($needUi -and $ManageUi)
    }
}

Write-Host ""
Write-Info "Clipvaz Dev Supervisor (profile=$Profile, instance=$Instance, watch=$($Watch.IsPresent))"
Write-Info "Shadow dir: $ShadowRoot (target/$Profile/*.exe stays unlocked!)"
Write-Info "Hotkeys: [R] Rebuild & swap all | [D] Daemon only | [U] UI only | [Q] Quit"
Write-Host ""

try {
    Swap-Targets -RebuildDaemon $ManageDaemon -RebuildUi $ManageUi -SkipBuild:$NoInitialBuild

    $lastSnapshot = if ($Watch) { Get-SourceSnapshot } else { $null }
    $pendingChanges = New-Object System.Collections.Generic.List[string]
    $lastChangeAt = $null
    $debounceMs = 600
    $lastPollAt = [DateTime]::UtcNow

    while ($true) {
        $quitRequested = $false
        try {
            Drain-AllLogs
            Check-ManagedHealth

            # Handle interactive hotkeys without blocking
            if (-not [Console]::IsInputRedirected -and [Console]::KeyAvailable) {
                $key = [Console]::ReadKey($true)
                switch ($key.Key) {
                    "R" {
                        Write-Info "Manual reload triggered (all managed targets)..."
                        Swap-Targets -RebuildDaemon $ManageDaemon -RebuildUi $ManageUi
                        if ($Watch) { $lastSnapshot = Get-SourceSnapshot }
                        $pendingChanges.Clear()
                        $lastChangeAt = $null
                    }
                    "D" {
                        if ($ManageDaemon) {
                            Write-Info "Manual reload triggered (daemon only)..."
                            Swap-Targets -RebuildDaemon $true -RebuildUi $false
                        } else {
                            Write-Warn "Daemon is not managed in -UiOnly mode."
                        }
                    }
                    "U" {
                        if ($ManageUi) {
                            Write-Info "Manual reload triggered (UI only)..."
                            Swap-Targets -RebuildDaemon $false -RebuildUi $true
                        } else {
                            Write-Warn "UI is not managed in -DaemonOnly mode."
                        }
                    }
                    "Q" {
                        Write-Info "Shutting down..."
                        $quitRequested = $true
                    }
                }
            }

            if ($quitRequested) { break }

            # Watch mode: poll source timestamps every 500ms with 600ms debounce
            if ($Watch) {
                $now = [DateTime]::UtcNow
                if (($now - $lastPollAt).TotalMilliseconds -ge 500) {
                    $lastPollAt = $now
                    $currentSnapshot = Get-SourceSnapshot
                    $diff = @(Compare-Snapshots $lastSnapshot $currentSnapshot)
                    if ($diff.Count -gt 0) {
                        foreach ($p in $diff) {
                            if (-not $pendingChanges.Contains($p)) { $pendingChanges.Add($p) }
                        }
                        $lastSnapshot = $currentSnapshot
                        $lastChangeAt = $now
                    }
                }

                if ($null -ne $lastChangeAt -and (($now - $lastChangeAt).TotalMilliseconds -ge $debounceMs)) {
                    $scope = Resolve-RebuildScope @($pendingChanges.ToArray())
                    $count = $pendingChanges.Count
                    $pendingChanges.Clear()
                    $lastChangeAt = $null

                    if ($scope.Daemon -or $scope.Ui) {
                        Write-Info "Detected $count file change(s) -> daemon=$($scope.Daemon), ui=$($scope.Ui)"
                        Swap-Targets -RebuildDaemon $scope.Daemon -RebuildUi $scope.Ui
                        # Refresh snapshot after build in case formatting or edits occurred
                        $lastSnapshot = Get-SourceSnapshot
                    }
                }
            }

            Render-SpinnerLine
        } catch {
            Write-Err "Supervisor caught error (staying alive): $($_.Exception.Message)"
            $script:BrokenReason = "transient error"
        }

        Start-Sleep -Milliseconds 120
    }
} finally {
    Clear-SpinnerLine
    Write-Info "Stopping managed processes..."
    Stop-UiGracefully
    Stop-DaemonGracefully
    Cleanup-OldGenerations
    Write-Ok "Clean exit."
}
