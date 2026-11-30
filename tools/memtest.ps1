<#
.SYNOPSIS
    Automated memory benchmark: Terse vs Chrome on identical page sets.

.DESCRIPTION
    Launches each contender in a throwaway profile, loads a fixed scenario, samples the summed
    PRIVATE working set of its whole process tree (browser + GPU + network + every renderer)
    every few seconds, then writes a CSV and prints a median summary.

    Private working set = memory only that process holds; shared DLL pages are not
    double-counted, so the totals are comparable across browsers.

    Terse runs with TERSE_DATA_DIR pointing at a temp folder (your real profile is untouched);
    your downloaded filter lists are copied in so ad blocking behaves as in daily use.

    Do not touch keyboard or mouse during Terse runs: tabs are cycled with Ctrl+Tab.

.PARAMETER Scenario
    idle | tabs6 | youtube   (default: all three)

.PARAMETER Contender
    terse | chrome   (default: both)

.PARAMETER Settle
    Seconds to sample after loading finishes (default 90).

.PARAMETER Reps
    Repetitions per contender/scenario; the summary uses the median (default 2).

.EXAMPLE
    .\tools\memtest.ps1 -Scenario tabs6 -Reps 3
#>
[CmdletBinding()]
param(
    [string[]]$Scenario = @('idle', 'tabs6', 'youtube'),
    [string[]]$Contender = @('terse', 'chrome'),
    [int]$Settle = 90,
    [int]$Reps = 2,
    [int]$Interval = 10,
    [string]$TerseExe = '',
    [string]$ExtraArgs = '',
    [switch]$DefaultAutoplay,
    [string]$ChromeExe = 'C:\Program Files\Google\Chrome\Application\chrome.exe'
)

$ErrorActionPreference = 'Stop'
$Here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $TerseExe) { $TerseExe = Join-Path $Here '..\target\bench\release\terse.exe' }
$TerseExe = (Resolve-Path $TerseExe).Path
$Out = Join-Path $Here '..\target\memtest'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$Stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$Csv = Join-Path $Out "mem-$Stamp.csv"
$KindCsv = Join-Path $Out "kinds-$Stamp.csv"
$RealData = Join-Path $env:LOCALAPPDATA 'terse\Terse\data'

$Scenarios = @{
    idle    = @{ urls = @(); load = 15 }
    tabs6   = @{
        urls = @(
            'https://en.wikipedia.org/wiki/Web_browser',
            'https://news.ycombinator.com/',
            'https://www.bbc.com/news',
            'https://github.com/microsoft/vscode',
            'https://www.cnn.com/',
            'https://www.theverge.com/'
        ); load = 12
    }
    youtube = @{ urls = @('https://www.youtube.com/watch?v=dQw4w9WgXcQ'); load = 30 }
    verge   = @{ urls = @('https://www.theverge.com/'); load = 30 }
    cnn     = @{ urls = @('https://www.cnn.com/'); load = 30 }
    cnn2    = @{ urls = @('https://www.cnn.com/', 'https://en.wikipedia.org/wiki/Web_browser'); load = 30 }
    bbc     = @{ urls = @('https://www.bbc.com/news'); load = 30 }
}

function Get-OwnedPids([int]$RootPid, [string]$Marker) {
    $procs = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, CommandLine
    $set = New-Object 'System.Collections.Generic.HashSet[int]'
    [void]$set.Add($RootPid)
    do {
        $before = $set.Count
        foreach ($p in $procs) {
            if ($set.Contains([int]$p.ParentProcessId)) { [void]$set.Add([int]$p.ProcessId) }
            elseif ($Marker -and $p.CommandLine -and $p.CommandLine.Contains($Marker)) { [void]$set.Add([int]$p.ProcessId) }
        }
    } while ($set.Count -ne $before)
    return $set
}

# Classify a process: renderer / gpu / network / storage / utility / browser (WebView2 or Chrome
# browser process) / shell (terse.exe itself) / crashpad / other.
function Get-Kind($Name, $Cmd) {
    if ($Name -eq 'terse.exe') { return 'shell' }
    if (-not $Cmd) { return 'other' }
    if ($Cmd -match '--type=renderer') { return 'renderer' }
    if ($Cmd -match '--type=gpu-process') { return 'gpu' }
    if ($Cmd -match '--type=crashpad') { return 'crashpad' }
    if ($Cmd -match '--type=utility') {
        if ($Cmd -match 'NetworkService') { return 'network' }
        if ($Cmd -match 'storage') { return 'storage' }
        if ($Cmd -match '--utility-sub-type=([\w\.]+)') { return 'utility:' + ($Matches[1] -replace '^.*\.', '') }
        return 'utility'
    }
    if ($Cmd -notmatch '--type=') { return 'browser' }
    return 'other'
}

function Get-Sample([int]$RootPid, [string]$Marker) {
    $ids = Get-OwnedPids $RootPid $Marker
    $info = @{}
    foreach ($p in (Get-CimInstance Win32_Process | Select-Object ProcessId, Name, CommandLine)) { $info[[int]$p.ProcessId] = $p }
    $priv = 0.0; $ws = 0.0; $n = 0; $kinds = @{}
    foreach ($r in (Get-CimInstance Win32_PerfRawData_PerfProc_Process)) {
        $id = [int]$r.IDProcess
        if ($ids.Contains($id)) {
            $priv += [double]$r.WorkingSetPrivate; $ws += [double]$r.WorkingSet; $n++
            $k = if ($info.ContainsKey($id)) { Get-Kind $info[$id].Name $info[$id].CommandLine } else { 'other' }
            if (-not $kinds.ContainsKey($k)) { $kinds[$k] = @{ n = 0; mb = 0.0 } }
            $kinds[$k].n++; $kinds[$k].mb += [double]$r.WorkingSetPrivate / 1MB
        }
    }
    [pscustomobject]@{ procs = $n; privMB = [math]::Round($priv / 1MB, 1); wsMB = [math]::Round($ws / 1MB, 1); kinds = $kinds }
}

function Stop-Owned([int]$RootPid, [string]$Marker) {
    $ids = Get-OwnedPids $RootPid $Marker
    foreach ($id in $ids) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Seconds 3
}

$shell = New-Object -ComObject WScript.Shell

function Start-Terse($Sc, $Dir) {
    New-Item -ItemType Directory -Force $Dir | Out-Null
    if (Test-Path (Join-Path $RealData 'adblock')) {
        Copy-Item (Join-Path $RealData 'adblock') (Join-Path $Dir 'adblock') -Recurse -Force
    }
    '{"restore_session":true,"telemetry":false,"perf_log":false}' | Set-Content (Join-Path $Dir 'settings.json')
    $tabs = @($Sc.urls | ForEach-Object { @{ url = $_; title = $_ } })
    @{ tabs = $tabs; active = 0 } | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $Dir 'session.json')
    $env:TERSE_DATA_DIR = $Dir
    $ap = if ($DefaultAutoplay) { '' } else { '--autoplay-policy=no-user-gesture-required ' }
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = ($ap + $ExtraArgs).Trim()
    $p = Start-Process $TerseExe -PassThru
    Remove-Item Env:TERSE_DATA_DIR, Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
    for ($i = 0; $i -lt 30; $i++) {
        $p.Refresh(); if ($p.MainWindowHandle -ne 0) { break }; Start-Sleep -Milliseconds 500
    }
    Start-Sleep -Seconds $Sc.load
    # Tabs restore lazily: visit each one so it really loads, as a user browsing would.
    for ($i = 1; $i -lt $Sc.urls.Count; $i++) {
        [void]$shell.AppActivate($p.Id)
        Start-Sleep -Milliseconds 400
        $shell.SendKeys('^{TAB}')
        Start-Sleep -Seconds $Sc.load
    }
    return $p
}

function Start-Chrome($Sc, $Dir) {
    New-Item -ItemType Directory -Force $Dir | Out-Null
    $a = @("--user-data-dir=$Dir", '--no-first-run', '--no-default-browser-check',
        '--autoplay-policy=no-user-gesture-required', '--new-window')
    if ($Sc.urls.Count -eq 0) { $a += 'about:blank' } else { $a += $Sc.urls }
    $p = Start-Process $ChromeExe -ArgumentList $a -PassThru
    Start-Sleep -Seconds ($Sc.load * [math]::Max(1, $Sc.urls.Count))
    return $p
}

'contender,scenario,rep,t_sec,procs,private_mb,ws_mb' | Set-Content $Csv
'contender,scenario,rep,t_sec,kind,count,private_mb' | Set-Content $KindCsv
$kindRows = @()
$rows = @()

foreach ($s in $Scenario) {
    $sc = $Scenarios[$s]
    foreach ($c in $Contender) {
        for ($rep = 1; $rep -le $Reps; $rep++) {
            $dir = Join-Path $env:TEMP "terse-memtest-$c-$s-$rep-$Stamp"
            Write-Host "== $c / $s / rep $rep"
            $p = if ($c -eq 'terse') { Start-Terse $sc $dir } else { Start-Chrome $sc $dir }
            try {
                $series = @()
                for ($t = 0; $t -le $Settle; $t += $Interval) {
                    $m = Get-Sample $p.Id $dir
                    $series += $m
                    "$c,$s,$rep,$t,$($m.procs),$($m.privMB),$($m.wsMB)" | Add-Content $Csv
                    foreach ($k in $m.kinds.Keys) {
                        "$c,$s,$rep,$t,$k,$($m.kinds[$k].n),$([math]::Round($m.kinds[$k].mb, 1))" | Add-Content $KindCsv
                    }
                    Start-Sleep -Seconds $Interval
                }
                $tail = $series | Select-Object -Last 3
                foreach ($k in $tail[-1].kinds.Keys) {
                    $kindRows += [pscustomobject]@{
                        scenario = $s; contender = $c; kind = $k; n = $tail[-1].kinds[$k].n
                        mb = [math]::Round(($tail | ForEach-Object { if ($_.kinds.ContainsKey($k)) { $_.kinds[$k].mb } else { 0 } } | Measure-Object -Average).Average, 1)
                    }
                }
                $rows += [pscustomobject]@{
                    contender = $c; scenario = $s; rep = $rep
                    finalMB   = [math]::Round(($tail | Measure-Object privMB -Average).Average, 1)
                    peakMB    = ($series | Measure-Object privMB -Maximum).Maximum
                    procs     = [int]($tail | Select-Object -Last 1).procs
                }
                Write-Host ("   final {0} MB private, peak {1} MB, {2} processes" -f $rows[-1].finalMB, $rows[-1].peakMB, $rows[-1].procs)
            }
            finally {
                Stop-Owned $p.Id $dir
                Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    }
}

function Get-Median($v) { $v = @($v | Sort-Object); $v[[int][math]::Floor(($v.Count - 1) / 2)] }

Write-Host "`n=== Summary (private working set, median of $Reps run(s)) ==="
$summary = $rows | Group-Object scenario, contender | ForEach-Object {
    [pscustomobject]@{
        scenario  = $_.Group[0].scenario
        contender = $_.Group[0].contender
        finalMB   = Get-Median ($_.Group | ForEach-Object finalMB)
        peakMB    = Get-Median ($_.Group | ForEach-Object peakMB)
        procs     = Get-Median ($_.Group | ForEach-Object procs)
    }
}
$summary | Sort-Object scenario, contender | Format-Table -AutoSize | Out-String | Write-Host
$summary | ConvertTo-Json | Set-Content (Join-Path $Out "summary-$Stamp.json")

Write-Host "`n=== Breakdown by process kind (private MB at end, median of $Reps run(s)) ==="
$kindRows | Group-Object scenario, contender, kind | ForEach-Object {
    [pscustomobject]@{
        scenario = $_.Group[0].scenario; contender = $_.Group[0].contender; kind = $_.Group[0].kind
        count = Get-Median ($_.Group | ForEach-Object n); mb = Get-Median ($_.Group | ForEach-Object mb)
    }
} | Sort-Object scenario, contender, @{ e = 'mb'; Descending = $true } | Format-Table -AutoSize | Out-String | Write-Host
Write-Host "CSV: $Csv"
