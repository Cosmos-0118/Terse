# Builds Terse-Setup-<version>.exe from a staged publish folder (scripts/stage-release.ps1).
#   pwsh installer/build.ps1 -Version 0.3.0 -PublishDir artifacts/publish
# Needs Inno Setup 6 (winget install JRSoftware.InnoSetup, or choco install innosetup --version=6.7.1, the version CI uses).
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$PublishDir,
    [string]$OutDir = 'artifacts',
    # MicrosoftEdgeWebview2Setup.exe to embed; downloaded and signature-checked when omitted.
    [string]$WebView2Bootstrapper = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Inno Setup stamps VersionInfoVersion as <Version>.0, which requires three numeric parts.
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version '$Version' must be three numbers, such as 0.3.0."
}

$candidates = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
)
$iscc = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) {
    $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($cmd) { $iscc = $cmd.Source }
}
if (-not $iscc) {
    throw 'Inno Setup 6 (ISCC.exe) was not found.'
}

$publish = (Resolve-Path $PublishDir).Path
if (-not (Test-Path (Join-Path $publish 'terse.exe'))) {
    throw 'The publish folder is missing terse.exe.'
}

New-Item -ItemType Directory -Force $OutDir | Out-Null
$out = (Resolve-Path $OutDir).Path

if (-not $WebView2Bootstrapper) {
    $fetch = Join-Path $PSScriptRoot '..\scripts\fetch-webview2.ps1'
    $WebView2Bootstrapper = & $fetch -OutDir (Join-Path $out 'deps') | Select-Object -Last 1
}
$bootstrapper = (Resolve-Path $WebView2Bootstrapper).Path

& $iscc /Qp "/DMyAppVersion=$Version" "/DBuildOutput=$publish" "/DWebView2Bootstrapper=$bootstrapper" "/O$out" (Join-Path $PSScriptRoot 'Terse.iss')
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE."
}

$setup = Join-Path $out "Terse-Setup-$Version.exe"
if (-not (Test-Path $setup)) {
    throw "Expected $setup was not produced."
}

Write-Host "Built installer: $setup"
$setup
