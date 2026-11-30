# Installs Terse-Setup silently into a scratch folder, launches terse.exe against a throwaway
# profile (TERSE_DATA_DIR) and checks that its main window comes up and stays up, then
# uninstalls and verifies the install folder is cleaned up.
#   pwsh installer/smoke-test.ps1 -Setup artifacts/Terse-Setup-0.0.0.exe

param(
    [Parameter(Mandatory)][string]$Setup,
    [int]$StaySeconds = 8
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$dir = Join-Path ([IO.Path]::GetTempPath()) ("terse-smoke-" + [guid]::NewGuid().ToString('N'))
$profileDir = Join-Path ([IO.Path]::GetTempPath()) ("terse-smoke-data-" + [guid]::NewGuid().ToString('N'))
$terseExe = Join-Path $dir 'terse.exe'
$uninstaller = Join-Path $dir 'unins000.exe'
$quiet = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')

function Invoke-Installer([string]$Path, [string[]]$Arguments, [string]$What, [int]$TimeoutSeconds = 300) {
    $p = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru
    if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        throw "$What did not finish within $TimeoutSeconds seconds."
    }
    if ($p.ExitCode -ne 0) {
        throw "$What exited with $($p.ExitCode)."
    }
}

function Wait-Gone([string]$Path, [int]$TimeoutSeconds = 30) {
    for ($i = 0; $i -lt $TimeoutSeconds -and (Test-Path $Path); $i++) {
        Start-Sleep -Seconds 1
    }
    return -not (Test-Path $Path)
}

$app = $null
$uninstalled = $false
$prevData = $env:TERSE_DATA_DIR
try {
    # /TASKS="" skips the optional desktop shortcut on the runner.
    Invoke-Installer (Resolve-Path $Setup).Path ($quiet + @('/CURRENTUSER', '/TASKS=""', "/DIR=`"$dir`"")) 'Setup'

    foreach ($file in 'terse.exe', 'unins000.exe') {
        if (-not (Test-Path (Join-Path $dir $file))) {
            throw "Not installed: $file"
        }
    }
    Write-Host "Installed to $dir"

    # The child inherits this variable, so the run never touches the real profile.
    $env:TERSE_DATA_DIR = $profileDir
    $app = Start-Process -FilePath $terseExe -WorkingDirectory $dir -PassThru

    $window = $false
    for ($i = 0; $i -lt 60; $i++) {
        if ($app.HasExited) {
            throw ("terse.exe exited during startup (exit code 0x{0:X8})." -f $app.ExitCode)
        }
        $app.Refresh()
        if ($app.MainWindowHandle -ne [IntPtr]::Zero) {
            $window = $true
            break
        }
        Start-Sleep -Milliseconds 500
    }
    if (-not $window) {
        throw 'terse.exe did not open its main window within 30 seconds.'
    }
    Write-Host "Main window is up: '$($app.MainWindowTitle)'"

    # Stay up for a while: catches crashes in WebView2 start-up and the first page load.
    Start-Sleep -Seconds $StaySeconds
    if ($app.HasExited) {
        throw ("terse.exe crashed after opening its window (exit code 0x{0:X8})." -f $app.ExitCode)
    }
    Write-Host "terse.exe stayed up for $StaySeconds seconds."

    Stop-Process -Id $app.Id -Force
    $app.WaitForExit(10000) | Out-Null
    $app = $null

    Invoke-Installer $uninstaller $quiet 'Uninstall'
    if (-not (Wait-Gone $terseExe)) {
        throw 'terse.exe is still present after uninstalling.'
    }
    $uninstalled = $true
    Write-Host 'Uninstalled cleanly.'
}
finally {
    if ($null -eq $prevData) { Remove-Item Env:TERSE_DATA_DIR -ErrorAction SilentlyContinue }
    else { $env:TERSE_DATA_DIR = $prevData }

    if ($app -and -not $app.HasExited) {
        Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue
        $app.WaitForExit(5000) | Out-Null
    }
    foreach ($proc in Get-Process -Name 'terse' -ErrorAction SilentlyContinue) {
        $p = $null
        try { $p = $proc.Path } catch { }
        if ($p -and $p.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
    }
    # WebView2 children of this run (their command line names the scratch profile) can hold the
    # profile folder briefly. Other apps' msedgewebview2.exe processes are left alone.
    Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains($profileDir) } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    if (-not $uninstalled -and (Test-Path $uninstaller)) {
        try { Invoke-Installer $uninstaller $quiet 'Uninstall (cleanup after failure)' } catch { Write-Warning "Cleanup: $_" }
        Wait-Gone $terseExe | Out-Null
    }
    Remove-Item $dir, $profileDir -Recurse -Force -ErrorAction SilentlyContinue
}
