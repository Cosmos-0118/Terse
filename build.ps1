<#
.SYNOPSIS
    Clean, build and launch Terse.

.DESCRIPTION
    1. Stops any running terse.exe (it locks the binary).
    2. Clears the previous build of this crate (dependencies stay cached).
    3. Builds.
    4. Launches the freshly built exe.

.PARAMETER Release
    Optimized build (target\release) instead of debug (target\debug).

.PARAMETER Full
    Wipe the entire target\ folder, including cached dependencies (slow rebuild).

.PARAMETER NoRun
    Clean and build only; don't launch.

.PARAMETER Test
    Run the unit tests (cargo test) instead of clean/build/launch.

.EXAMPLE
    .\build.ps1             # debug: clean, build, launch
    .\build.ps1 -Release    # release: clean, build, launch
    .\build.ps1 -Full       # wipe target\ first
    .\build.ps1 -Test       # unit tests
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Full,
    [switch]$NoRun,
    [switch]$Test
)

$ErrorActionPreference = "Stop"
Set-Location -LiteralPath $PSScriptRoot

$profileDir = if ($Release) { "release" } else { "debug" }
$profileFlag = if ($Release) { "--release" } else { "" }
$exe = Join-Path $PSScriptRoot "target\$profileDir\terse.exe"

function Find-VcVars {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $root = & $vswhere -latest -products * `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath 2>$null
        if ($root) {
            $bat = Join-Path $root "VC\Auxiliary\Build\vcvars64.bat"
            if (Test-Path $bat) { return $bat }
        }
    }
    @(
        "C:\Program Files\Microsoft Visual Studio\18\Community\VC\Auxiliary\Build\vcvars64.bat",
        "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
        "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}

# 1. Stop a running instance so the exe isn't locked.
$running = Get-Process -Name terse -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "Stopping running Terse..." -ForegroundColor Yellow
    $running | Stop-Process -Force
    $running | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
}

# 2-3. Clean + build in one MSVC-initialised shell.
$clean = if ($Full) { "cargo clean" } else { "cargo clean -p terse $profileFlag" }
$steps = "$clean && cargo build $profileFlag"
if ($Test) { $steps = "cargo test" }

$vcvars = Find-VcVars
if ($vcvars) {
    Write-Host "MSVC environment: $vcvars" -ForegroundColor Cyan
    $steps = "`"$vcvars`" >nul && $steps"
} else {
    Write-Warning "vcvars64.bat not found; building with the current environment."
}

if ($Test) {
    Write-Host "> cargo test" -ForegroundColor Cyan
} else {
    Write-Host "> $clean" -ForegroundColor Cyan
    Write-Host "> cargo build $profileFlag" -ForegroundColor Cyan
}
cmd /c $steps
if ($LASTEXITCODE -ne 0) {
    Write-Host "Failed (exit $LASTEXITCODE)." -ForegroundColor Red
    exit $LASTEXITCODE
}
if ($Test) { exit 0 }

if (-not (Test-Path $exe)) {
    Write-Host "Build succeeded but $exe is missing." -ForegroundColor Red
    exit 1
}
Write-Host "Built: $exe" -ForegroundColor Green

# 4. Launch (detached).
if (-not $NoRun) {
    Write-Host "Launching Terse..." -ForegroundColor Green
    Start-Process -FilePath $exe -WorkingDirectory $PSScriptRoot
}
