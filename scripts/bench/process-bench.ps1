# MailShelf §3 process-level benchmark: startup, RAM (full process tree), idle CPU.
#
# Compares the real shipped binaries:
#   * Electron 33 (worktree baseline, win-unpacked\MailShelf.exe, v1.0.39)
#   * Tauri      (target\release\mailshelf.exe, final HEAD)
#
# Both run against identical synthetic data (10 000 accounts) in ISOLATED
# profile dirs — copies of the ops-bench data dirs — and a per-profile
# WebView2/Chromium cache under -DataDir. The real %APPDATA%/MailShelf and
# %LOCALAPPDATA% profiles are never referenced.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\bench\process-bench.ps1 [-Runs 3] [-OutDir .verify\bench\process]
#
# Cold start: profile + browser cache wiped before launch.
# Warm start: profile kept (DB/crypto/cache warm), only the process is restarted.
# Each measurement ends in JSON files consumed by scripts/bench/aggregate.mjs.

param(
    [int]$Runs = 3,
    [string]$OutDir = '.verify\bench\process',
    [string]$RepoRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
    [string]$ElectronExe = '',
    [string]$ElectronSeed = '.verify\bench\electron-data\r1',
    [string]$TauriExe = 'src-tauri\target\release\mailshelf.exe',
    [string]$TauriSeed = '.verify\bench\tauri-data\r1',
    [int]$IdleSeconds = 20
)

$ErrorActionPreference = 'Stop'
Set-Location $RepoRoot
if (-not $ElectronExe) { $ElectronExe = '.worktrees\electron-baseline\release\win-unpacked\MailShelf.exe' }

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$outFull = (Resolve-Path $OutDir).Path

function Kill-Tree([int]$Root) {
    # Children first, then the root; only PIDs we started.
    $kids = Get-CimInstance Win32_Process -Filter "ParentProcessId=$Root" -ErrorAction SilentlyContinue
    foreach ($k in $kids) { Kill-Tree ([int]$k.ProcessId) }
    Stop-Process -Id $Root -Force -ErrorAction SilentlyContinue
}

function Get-Tree($RootId) {
    $acc = @{}
    $queue = New-Object System.Collections.Queue
    $queue.Enqueue($RootId)
    while ($queue.Count) {
        $cur = $queue.Dequeue()
        if ($acc.ContainsKey($cur)) { continue }
        $procs = Get-CimInstance Win32_Process -Filter "ProcessId=$cur" -ErrorAction SilentlyContinue
        if (-not $procs -and $cur -eq $RootId) {
            # The launched root may already be gone (e.g. Electron relaunch); its
            # in-memory Process object still reports total CPU time.
            try {
                $op = Get-Process -Id $RootId -ErrorAction Stop
                $acc[$RootId] = [pscustomobject]@{
                    ProcessId      = $RootId
                    WorkingSetSize = [double]$op.WorkingSet64 / 1KB
                    UserModeTime   = $op.UserProcessorTime.Ticks
                    KernelModeTime = 0
                }
            } catch { }
        }
        foreach ($p2 in $procs) { $acc[[int]$p2.ProcessId] = $p2 }
        $kids = Get-CimInstance Win32_Process -Filter "ParentProcessId=$cur" -ErrorAction SilentlyContinue
        foreach ($k in $kids) { $queue.Enqueue([int]$k.ProcessId) }
    }
    return $acc.Values
}

function Get-TreeRamKb($RootId) {
    # Win32_Process.WorkingSetSize — NOT the .NET WorkingSet64 name. Documented
    # as KB but empirically bytes for GUI processes; cross-checked against
    # Get-Process WorkingSet64. Sum across the whole tree (Chromium/WebView2
    # children included) and normalise to KB.
    $total = [double]0
    foreach ($pr in Get-Tree $RootId) {
        if ($null -ne $pr.WorkingSetSize) { $total += [double]$pr.WorkingSetSize }
    }
    $total / 1024
}

function Get-TreeCpuMs($RootId) {
    # UserModeTime/KernelModeTime are UInt64 100-ns units; sum explicitly
    # (Measure-Object with two properties returns one result per property).
    $total = [double]0
    foreach ($pr in Get-Tree $RootId) {
        if ($null -ne $pr.UserModeTime) { $total += [double]$pr.UserModeTime }
        if ($null -ne $pr.KernelModeTime) { $total += [double]$pr.KernelModeTime }
    }
    $total / 1000
}

function Dir-SizeMB($Path) {
    if (-not (Test-Path $Path)) { return $null }
    [math]::Round(((Get-ChildItem -Recurse -File $Path | Measure-Object -Property Length -Sum).Sum) / 1MB, 2)
}

function Invoke-Run {
    param($App, $Exe, $Seed, $Base, [switch]$Warm)

    $profile = Join-Path $Base 'profile'
    $wv2 = Join-Path $profile 'webview2'

    if (-not $Warm) {
        if (Test-Path $Base) { Remove-Item -Recurse -Force $Base -ErrorAction SilentlyContinue }
    }
    if (-not (Test-Path $profile)) {
        New-Item -ItemType Directory -Force -Path $profile | Out-Null
        Get-ChildItem (Join-Path $RepoRoot $Seed) | Copy-Item -Destination $profile -Recurse -Force
        # Do not ship previous bench outputs into the profile
        Remove-Item -Force (Join-Path $profile 'bench-export.json') -ErrorAction SilentlyContinue
    }

    $env:MAILSHELF_DATA_DIR = $profile          # honoured by Tauri; ignored by Electron
    Set-Item env:WEBVIEW2_USER_DATA_FOLDER -Value $wv2 -ErrorAction SilentlyContinue
    $cliArgs = @()                              # fresh array per launch
    if ($App -eq 'electron') {
        # Chromium-level isolation; Tauri is isolated via MAILSHELF_DATA_DIR and
        # must not receive unknown switches.
        $cliArgs = @("--user-data-dir=$profile", '--no-first-run')
    }

    $t0 = Get-Date
    if ($cliArgs.Count -eq 0) {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -PassThru
    } else {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -ArgumentList $cliArgs -PassThru
    }
    $windowMs = $null
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 50
        $p.Refresh()
        if ($p.HasExited) { break }
        if ($p.MainWindowHandle -ne 0) {
            $windowMs = [math]::Round(((Get-Date) - $t0).TotalMilliseconds, 1)
            break
        }
    }
    if ($p.HasExited -or $null -eq $windowMs) {
        $kind = if ($Warm) { 'warm' } else { 'cold' }
        throw "$App $kind start failed (exited=$($p.HasExited))"
    }

    # Let the app settle, then sample the full process tree over IdleSeconds.
    Start-Sleep -Seconds 5
    $ramSamples = @()
    $cpu0 = Get-TreeCpuMs $p.Id
    $tStart = Get-Date
    $peakRam = 0
    $sampleDeadline = $tStart.AddSeconds($IdleSeconds)
    while ((Get-Date) -lt $sampleDeadline) {
        Start-Sleep -Milliseconds 1000
        $ram = Get-TreeRamKb $p.Id
        if ($ram -gt $peakRam) { $peakRam = $ram }
        $ramSamples += $ram
    }
    $cpu1 = Get-TreeCpuMs $p.Id
    $wallSec = ((Get-Date) - $tStart).TotalSeconds
    $idleCpuPct = [math]::Round((($cpu1 - $cpu0) / 1000) / $wallSec / $env:NUMBER_OF_PROCESSORS * 100, 3)

    $tree = Get-Tree $p.Id
    Kill-Tree $p.Id

    [pscustomobject]@{
        app             = $App
        warm            = [bool]$Warm.IsPresent
        startup_ms      = $windowMs
        idle_ram_kb     = [math]::Round(($ramSamples | Measure-Object -Average).Average, 0)
        peak_ram_kb     = [math]::Round($peakRam, 0)
        idle_cpu_pct    = $idleCpuPct
        process_count   = $tree.Count
        profile_mb      = Dir-SizeMB $Base
    }
}

$results = @()
foreach ($run in 1..$Runs) {
    foreach ($app in @(
        @{ name = 'electron'; exe = $ElectronExe; seed = $ElectronSeed },
        @{ name = 'tauri';    exe = $TauriExe;    seed = $TauriSeed }
    )) {
        $base = Join-Path $outFull "$($app.name)-run$run"
        $cold = Invoke-Run $app.name $app.exe $app.seed $base
        $results += $cold
        Write-Host ("run{0} {1,-8} cold: {2} ms, {3:N0} KB tree, cpu {4}%" -f $run, $app.name, $cold.startup_ms, $cold.idle_ram_kb, $cold.idle_cpu_pct)
        $warm = Invoke-Run $app.name $app.exe $app.seed $base -Warm
        $results += $warm
        Write-Host ("run{0} {1,-8} warm: {2} ms, {3:N0} KB tree, cpu {4}%" -f $run, $app.name, $warm.startup_ms, $warm.idle_ram_kb, $warm.idle_cpu_pct)
    }
}

$results | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $outFull 'process-results.json') -Encoding UTF8
Remove-Item Env:MAILSHELF_DATA_DIR -ErrorAction SilentlyContinue
Remove-Item Env:WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue
Write-Host "saved -> $outFull\process-results.json"
