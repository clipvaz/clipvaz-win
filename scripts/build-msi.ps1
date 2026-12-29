# Builds the per-user Windows MSI installer using WiX Toolset v5 (`packaging/windows/clipvaz.wxs`).
# Emits `dist/clipvaz-<version>-windows-x64.msi`.
param(
    [switch]$SkipBuild
)
$ErrorActionPreference = "Stop"

if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
    throw "WiX CLI ('wix') not found. Install via: dotnet tool install --global wix --version 5.0.2"
}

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
    $readmePath = Join-Path $repoRoot "README.md"
    $securityPath = Join-Path $repoRoot "SECURITY.md"
    $iconPath = Join-Path $repoRoot "packaging\windows\clipvaz.ico"
    $licenseRtf = Join-Path $repoRoot "packaging\windows\license.rtf"
    $wxsPath = Join-Path $repoRoot "packaging\windows\clipvaz.wxs"

    foreach ($p in @($daemonExe, $uiExe, $readmePath, $securityPath, $iconPath, $licenseRtf, $wxsPath)) {
        if (-not (Test-Path $p)) { throw "Missing required input: $p" }
    }

    $distDir = Join-Path $repoRoot "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    $msiPath = Join-Path $distDir "clipvaz-$version-windows-x64.msi"
    if (Test-Path $msiPath) { Remove-Item -Force $msiPath }

    wix build $wxsPath `
        -arch x64 `
        -ext WixToolset.UI.wixext `
        -ext WixToolset.Util.wixext `
        -d "ProductVersion=$version" `
        -d "DaemonExe=$daemonExe" `
        -d "UiExe=$uiExe" `
        -d "ReadmePath=$readmePath" `
        -d "SecurityPath=$securityPath" `
        -d "IconPath=$iconPath" `
        -d "LicenseRtf=$licenseRtf" `
        -o $msiPath

    if ($LASTEXITCODE -ne 0) { throw "wix build failed with exit code $LASTEXITCODE" }

    $hash = (Get-FileHash -Algorithm SHA256 -Path $msiPath).Hash.ToLowerInvariant()
    Write-Output "Built MSI: $msiPath"
    Write-Output "$hash  $(Split-Path -Leaf $msiPath)"
} finally {
    Pop-Location
}
