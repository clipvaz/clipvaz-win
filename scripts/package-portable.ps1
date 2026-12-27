# Builds and packages Clipvaz portable ZIP for Windows 11 x64 (`P5-04`).
# Emits `dist/clipvaz-<version>-windows-x64-portable.zip` and `dist/SHA256SUMS.txt`.
param(
    [switch]$SkipBuild
)
$ErrorActionPreference = "Stop"

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $repoRoot
try {
    if (-not $SkipBuild) {
        cargo build --release --locked -p clipvaz-daemon -p clipvaz-ui
        if ($LASTEXITCODE -ne 0) { throw "Release build failed with exit code $LASTEXITCODE" }
    }

    $cargoToml = Get-Content (Join-Path $repoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $version = $Matches[1]
    } else {
        throw "Could not read workspace version from Cargo.toml"
    }

    $daemonExe = Join-Path $repoRoot "target\release\clipvaz-daemon.exe"
    $uiExe = Join-Path $repoRoot "target\release\clipvaz-ui.exe"
    if (-not (Test-Path $daemonExe)) { throw "Missing $daemonExe" }
    if (-not (Test-Path $uiExe)) { throw "Missing $uiExe" }

    $distDir = Join-Path $repoRoot "dist"
    $stageDir = Join-Path $distDir "stage-$version"
    $zipPath = Join-Path $distDir "clipvaz-$version-windows-x64-portable.zip"
    $sumsPath = Join-Path $distDir "SHA256SUMS.txt"

    if (Test-Path $stageDir) { Remove-Item -Recurse -Force $stageDir }
    if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

    try {
        Copy-Item $daemonExe (Join-Path $stageDir "clipvaz-daemon.exe")
        Copy-Item $uiExe (Join-Path $stageDir "clipvaz-ui.exe")
        $readme = Join-Path $repoRoot "README.md"
        if (Test-Path $readme) {
            Copy-Item $readme (Join-Path $stageDir "README.md")
        }

        Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal
    } finally {
        if (Test-Path $stageDir) { Remove-Item -Recurse -Force $stageDir }
    }

    $entries = @($daemonExe, $uiExe, $zipPath)
    $lines = foreach ($file in $entries) {
        $hash = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLowerInvariant()
        $name = Split-Path -Leaf $file
        "$hash  $name"
    }
    Set-Content -Path $sumsPath -Value ($lines -join "`n") -Encoding ascii

    Write-Output "Packaged: $zipPath"
    Write-Output "Checksums: $sumsPath"
    $lines | ForEach-Object { Write-Output $_ }
} finally {
    Pop-Location
}
