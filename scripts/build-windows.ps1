# Build lanmesh.exe on Windows and package it as release\lanmesh-<version>-windows-x64.zip
#
# Requirements (no Visual Studio needed):
#   - Rust (rustup):  https://rustup.rs
#   - LLVM-MinGW:     winget install MartinStorsjo.LLVM-MinGW.MSVCRT
#
# If Visual Studio Build Tools (MSVC) are installed you can instead run:
#   .\scripts\build-windows.ps1 -Target x86_64-pc-windows-msvc
param(
    [string]$Target = "x86_64-pc-windows-gnullvm"
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Make cargo and LLVM-MinGW reachable even in a shell opened before they were installed.
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
if ($Target -like "*gnullvm") {
    if (-not (Get-Command x86_64-w64-mingw32-clang -ErrorAction SilentlyContinue)) {
        $llvm = Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\MartinStorsjo.LLVM-MinGW.*\*\bin" -Directory -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $llvm) { throw "LLVM-MinGW not found. Install it with: winget install MartinStorsjo.LLVM-MinGW.MSVCRT" }
        $env:Path = "$($llvm.FullName);$env:Path"
    }
}

# rustup/cargo report progress on stderr; do not let PowerShell treat that as an error.
$ErrorActionPreference = "Continue"
rustup target add $Target
if ($LASTEXITCODE -ne 0) { throw "rustup target add failed" }
cargo build --release --target $Target
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$ErrorActionPreference = "Stop"

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "lanmesh-$version-windows-x64"
$stage = Join-Path $root "dist\$name"
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item "target\$Target\release\lanmesh.exe" $stage
Copy-Item scripts\install-windows.ps1, README.md, README.vi.md $stage
Copy-Item examples $stage -Recurse

New-Item -ItemType Directory -Force release | Out-Null
$zip = Join-Path $root "release\$name.zip"
Remove-Item $zip -Force -ErrorAction SilentlyContinue
Compress-Archive -Path "$stage\*" -DestinationPath $zip
Write-Host "Built $zip"
