# Stages the release binary and the files that ship with it into a clean publish folder,
# then validates the layout. Everything else (filters, Start Page, icons) is embedded in terse.exe.
#   pwsh scripts/stage-release.ps1 -ReleaseDir target/release -Output artifacts/publish

param(
    [string]$ReleaseDir = 'target/release',
    [string]$Output = 'artifacts/publish'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$srcDir = if ([IO.Path]::IsPathRooted($ReleaseDir)) { $ReleaseDir } else { Join-Path $repoRoot $ReleaseDir }
$outDir = if ([IO.Path]::IsPathRooted($Output)) { $Output } else { Join-Path $repoRoot $Output }

if (Test-Path $outDir) {
    Remove-Item $outDir -Recurse -Force
}
New-Item -ItemType Directory -Force $outDir | Out-Null

$exe = Join-Path $srcDir 'terse.exe'
if (-not (Test-Path $exe -PathType Leaf)) {
    throw "Missing release binary: $exe (build with ``cargo build --release --locked``)"
}
Copy-Item $exe -Destination (Join-Path $outDir 'terse.exe') -Force

# License, third-party notices, and README shipped alongside terse.exe.
foreach ($name in 'LICENSE', 'THIRD_PARTY_NOTICES.md', 'README.md') {
    $src = Join-Path $repoRoot $name
    if (Test-Path $src -PathType Leaf) {
        Copy-Item $src -Destination (Join-Path $outDir $name) -Force
    }
}

$staged = Join-Path $outDir 'terse.exe'
if ((Get-Item $staged).Length -eq 0) {
    throw "Staged binary is empty: $staged"
}

Write-Host "Staged release layout in ${outDir}:"
Get-ChildItem $outDir | Select-Object Name, @{
    Name = 'SizeMB'
    Expression = { [math]::Round($_.Length / 1MB, 2) }
} | Format-Table -AutoSize
