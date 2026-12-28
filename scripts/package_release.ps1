param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

$CargoToml = Get-Content (Join-Path $Root "Cargo.toml") -Raw
if ($CargoToml -match 'version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    throw "Could not read version from Cargo.toml"
}

if (-not $SkipBuild) {
    Write-Host "[1/3] Building release binary (v$Version)..."
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed" }
}

$ExePath = Join-Path $Root "target\release\omenway.exe"
if (-not (Test-Path $ExePath)) { throw "Release binary not found at $ExePath" }

$DistDir = Join-Path $Root "dist"
$PortableStage = Join-Path $DistDir "Omenway-v$Version-Portable"
$PortableZip = Join-Path $DistDir "Omenway-v$Version-Portable.zip"

Write-Host "[2/3] Packaging Portable distribution -> $PortableZip"
if (Test-Path $PortableStage) { Remove-Item -Recurse -Force $PortableStage }
if (Test-Path $PortableZip) { Remove-Item -Force $PortableZip }
New-Item -ItemType Directory -Force -Path $PortableStage | Out-Null

Copy-Item $ExePath (Join-Path $PortableStage "omenway.exe")
Copy-Item (Join-Path $Root "LICENSE") (Join-Path $PortableStage "LICENSE")
Copy-Item (Join-Path $Root "README.md") (Join-Path $PortableStage "README.md")
Set-Content -Path (Join-Path $PortableStage "portable.flag") -Value "portable" -NoNewline

Compress-Archive -Path (Join-Path $PortableStage "*") -DestinationPath $PortableZip -CompressionLevel Optimal
Remove-Item -Recurse -Force $PortableStage

# Copy standalone omenway.exe into dist/ as well (used by Portable self-updater asset)
Copy-Item $ExePath (Join-Path $DistDir "omenway.exe") -Force

Write-Host "[3/3] Checking Inno Setup compiler (ISCC.exe)..."
$Iscc = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $Iscc) {
    $DefaultIscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
    if (Test-Path $DefaultIscc) { $Iscc = $DefaultIscc }
}

if ($Iscc) {
    & $Iscc (Join-Path $Root "installer\setup.iss")
    if ($LASTEXITCODE -ne 0) { throw "ISCC.exe failed" }
} else {
    Write-Host "ISCC.exe not installed — skipped Inno Setup build (installer\setup.iss is ready)."
}

Get-ChildItem $DistDir | Select-Object Name, @{N='SizeMB';E={[math]::Round($_.Length/1MB,2)}}
