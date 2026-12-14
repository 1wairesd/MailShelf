# MailShelf §2 startup benchmark — separates two distinct moments:
#   * window_shown_ms  — native MainWindowHandle first becomes non-zero (OS window
#                        is on screen), measured by this script.
#   * ui_ready_ms      — renderer is fully interactive (first virtualized account
#                        rows present), measured over CDP by scripts/bench/cdp-ready.mjs.
# Both shipped binaries are used AS-IS (no rebuild): Electron gets
# --remote-debugging-port, Tauri's WebView2 gets it via
# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS. Isolated, seeded 10k profiles; the real
# %APPDATA% profile is never touched. Cold start (profile + webview cache wiped).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\bench\startup-bench.ps1 -Runs 5
# Output: .verify\bench\startup\startup-results.json

param(
    [int]$Runs = 5,
    [string]$OutDir = '.verify\bench\startup',
    [string]$RepoRoot = '',
    [string]$ElectronExe = '',
    [string]$ElectronSeed = '.verify\bench\electron-data\r1',
    [string]$TauriExe = 'src-tauri\target\release\mailshelf.exe',
    [string]$TauriSeed = '.verify\bench\tauri-data\r1',
    [int]$BasePort = 9400
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrEmpty($RepoRoot)) {
    if ($PSScriptRoot) { $RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot) }
    else { $RepoRoot = (Get-Location).Path }
}
Set-Location $RepoRoot
if (-not $ElectronExe) { $ElectronExe = '.worktrees\electron-baseline\release\win-unpacked\MailShelf.exe' }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$outFull = (Resolve-Path $OutDir).Path

function Kill-Tree([int]$Root) {
    $all = Get-CimInstance Win32_Process
    $byParent = @{}
    foreach ($x in $all) {
        $pp = [int]$x.ParentProcessId
        if (-not $byParent.ContainsKey($pp)) { $byParent[$pp] = @() }
        $byParent[$pp] += [int]$x.ProcessId
    }
    $seen = New-Object 'System.Collections.Generic.HashSet[int]'
    $q = New-Object System.Collections.Queue
    $q.Enqueue($Root)
    $order = @()
    while ($q.Count) {
        $cur = [int]$q.Dequeue()
        if (-not $seen.Add($cur)) { continue }
        $order += $cur
        if ($byParent.ContainsKey($cur)) { foreach ($c in $byParent[$cur]) { $q.Enqueue($c) } }
    }
    # Kill children before the root so relaunchers don't respawn.
    for ($i = $order.Count - 1; $i -ge 0; $i--) { Stop-Process -Id $order[$i] -Force -ErrorAction SilentlyContinue }
}

function Invoke-StartupRun {
    param($App, $Exe, $Seed, [int]$Port, $Base)

    $profile = Join-Path $Base 'profile'
    $wv2 = Join-Path $profile 'webview2'
    # Cold start: wipe profile + webview cache every run.
    if (Test-Path $Base) { Remove-Item -Recurse -Force $Base -ErrorAction SilentlyContinue }
    New-Item -ItemType Directory -Force -Path $profile | Out-Null
    Get-ChildItem (Join-Path $RepoRoot $Seed) | Copy-Item -Destination $profile -Recurse -Force
    Remove-Item -Force (Join-Path $profile 'bench-export.json') -ErrorAction SilentlyContinue

    $env:MAILSHELF_DATA_DIR = $profile
    Set-Item env:WEBVIEW2_USER_DATA_FOLDER -Value $wv2 -ErrorAction SilentlyContinue
    Set-Item env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -Value "--remote-debugging-port=$Port" -ErrorAction SilentlyContinue

    $cliArgs = @()
    if ($App -eq 'electron') {
        $cliArgs = @("--user-data-dir=$profile", '--no-first-run', "--remote-debugging-port=$Port")
    }

    $cdpOut = Join-Path $Base 'cdp.json'
    $t0 = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    if ($cliArgs.Count -eq 0) {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -PassThru
    } else {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -ArgumentList $cliArgs -PassThru
    }

    # Launch the CDP poller concurrently so its startup overlaps the app boot.
    $node = Start-Process -FilePath 'node' -PassThru -NoNewWindow `
        -ArgumentList @((Join-Path $RepoRoot 'scripts\bench\cdp-ready.mjs'), '--port', "$Port", '--t0', "$t0", '--timeout', '45000') `
        -RedirectStandardOutput $cdpOut

    # Window-shown: poll the native handle.
    $windowShownMs = $null
    $deadline = [DateTimeOffset]::UtcNow.AddSeconds(60)
    while ([DateTimeOffset]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 10
        $p.Refresh()
        if ($p.HasExited) { break }
        if ($p.MainWindowHandle -ne 0) {
            $windowShownMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $t0
            break
        }
    }
    if ($null -eq $windowShownMs) {
        Kill-Tree $p.Id
        throw "$App startup failed: window never appeared (exited=$($p.HasExited))"
    }

    # Wait for the CDP poller to record ui-ready (bounded).
    $nodeDeadline = [DateTimeOffset]::UtcNow.AddSeconds(50)
    while (-not $node.HasExited -and [DateTimeOffset]::UtcNow -lt $nodeDeadline) {
        Start-Sleep -Milliseconds 50
        $node.Refresh()
    }
    Stop-Process -Id $node.Id -Force -ErrorAction SilentlyContinue
    Kill-Tree $p.Id

    $cdp = $null
    if (Test-Path $cdpOut) {
        $raw = (Get-Content $cdpOut -Raw -ErrorAction SilentlyContinue)
        if ($raw) { try { $cdp = $raw.Trim() | ConvertFrom-Json } catch { } }
    }
    $uiReadyMs = if ($cdp) { $cdp.ui_ms } else { $null }
    [pscustomobject]@{
        app              = $App
        port             = $Port
        window_shown_ms  = $windowShownMs
        ui_ready_ms      = $uiReadyMs
        cdp_target_ms    = if ($cdp) { $cdp.target_ms } else { $null }
        cdp_dom_ms       = if ($cdp) { $cdp.dom_ms } else { $null }
        cdp_stage        = if ($cdp) { $cdp.stage } else { 'no-output' }
    }
}

$results = @()
foreach ($run in 1..$Runs) {
    foreach ($app in @(
        @{ name = 'electron'; exe = $ElectronExe; seed = $ElectronSeed; port = $BasePort + ($run * 2) },
        @{ name = 'tauri';    exe = $TauriExe;    seed = $TauriSeed;   port = $BasePort + ($run * 2) + 1 }
    )) {
        $base = Join-Path $outFull "$($app.name)-run$run"
        $r = Invoke-StartupRun $app.name $app.exe $app.seed $app.port $base
        $results += $r
        Write-Host ("run{0} {1,-8} window_shown={2}ms ui_ready={3}ms (target={4} dom={5} stage={6})" -f `
            $run, $app.name, $r.window_shown_ms, $r.ui_ready_ms, $r.cdp_target_ms, $r.cdp_dom_ms, $r.cdp_stage)
        Start-Sleep -Seconds 2
    }
}

$results | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $outFull 'startup-results.json') -Encoding UTF8
Remove-Item Env:MAILSHELF_DATA_DIR -ErrorAction SilentlyContinue
Remove-Item Env:WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue
Remove-Item Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
Write-Host "saved -> $outFull\startup-results.json"
