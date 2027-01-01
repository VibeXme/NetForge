#Requires -Version 7
# Builds and tests everything. Run from anywhere. -Installer also makes the setup, which takes some minutes more,
# and -NoTests makes only that.
param([switch]$Installer, [switch]$NoTests)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
function Invoke-Step($what, [scriptblock]$do) { Write-Host "== $what"; & $do; if ($LASTEXITCODE) { throw "$what failed" } }
Push-Location "$PSScriptRoot\.."
try {
    if (-not $NoTests) {
        Invoke-Step 'clippy' { cargo clippy --workspace --all-targets -- -D warnings }
        Invoke-Step 'tests' { cargo test --workspace }
        Invoke-Step 'extension' { node --test "extension/rules.test.js" }
    }
    if ($Installer) {
        # Keeps the builder's user name and folders out of the programs.
        $cargo = $env:CARGO_HOME ?? "$HOME\.cargo"
        $clean = "target.x86_64-pc-windows-msvc.rustflags=['--remap-path-prefix=$cargo=cargo', '--remap-path-prefix=$PWD=netforge']"
        # The same for C code, where long paths come with Windows' short folder names.
        $short = (New-Object -ComObject Scripting.FileSystemObject).GetFolder($cargo).ShortPath
        $env:CL = "`"/d1trimfile:$cargo`" `"/d1trimfile:$short`" $env:CL"
        Invoke-Step 'app' { cargo build --release --workspace --config $clean }
        $nsis = "$env:LOCALAPPDATA\tauri\NSIS-3.13\makensis.exe", "${env:ProgramFiles(x86)}\NSIS\makensis.exe" | Where-Object { Test-Path $_ } | Select-Object -First 1
        if (-not $nsis) { throw 'NSIS is missing. Install it from nsis.sourceforge.io' }
        $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(.+?)"').Groups[1].Value
        Invoke-Step 'installer' { & $nsis /V2 "/DVERSION=$version" 'apps\desktop\native\installer.nsi' }
        Write-Host "The setup is target\release\NetForge_${version}_x64-setup.exe"
    }
} finally { Pop-Location }
Write-Host 'All good.'
