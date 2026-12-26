# PowerShell: .\build.ps1 [-Test]
param([switch]$Test)
$ErrorActionPreference = 'Stop'

$oldHome = $env:CARGO_HOME
$oldRustup = $env:RUSTUP_HOME
$oldPath = $env:Path
Push-Location $PSScriptRoot
try {
    if (Test-Path -LiteralPath '.tools\cargo\bin\cargo.exe') {
        $env:CARGO_HOME = "$PSScriptRoot\.tools\cargo"
        $env:RUSTUP_HOME = "$PSScriptRoot\.tools\rustup"
        $env:Path = "$env:CARGO_HOME\bin;$oldPath"
    }
    if ($Test) {
        cargo test --locked
        if ($LASTEXITCODE -ne 0) { throw "Tests failed" }
        cargo clippy --locked --all-targets -- -D warnings
        if ($LASTEXITCODE -ne 0) { throw "Clippy failed" }
    }
    cargo build --locked --release
    if ($LASTEXITCODE -ne 0) { throw "Release build failed" }
    New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
    Copy-Item -LiteralPath 'target\release\winmon.exe' -Destination 'dist\WinMon.exe' -Force
    Get-Item -LiteralPath 'dist\WinMon.exe' | Select-Object FullName, Length
} finally {
    Pop-Location
    $env:CARGO_HOME = $oldHome
    $env:RUSTUP_HOME = $oldRustup
    $env:Path = $oldPath
}
