# MailShelf startup sweep — profiles the full pipeline across account scales.
#
# Methodology: for each (app, account-count) it creates ONE persistent isolated
# profile and launches the app `Runs` times against it. Launch #1 therefore
# measures a COLD WebView2/Chromium user-data-folder (what a brand-new install
# sees once); launches #2..N measure a WARM profile (what a returning user sees
# on every normal launch). Each launch records native window-shown plus the CDP
# milestones (webview target, first-contentful-paint = first meaningful render,
# load-complete, interactive) and the raw resource timing.
#
# The earlier single-shot harness recreated the profile every run, so it only
# ever saw the cold path and overstated Tauri's real startup.
#
# Real %APPDATA% is never touched (isolated MAILSHELF_DATA_DIR / --user-data-dir).
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts\bench\startup-sweep.ps1 -Runs 4
# Output: .verify\bench\startup-sweep\sweep.json

param(
    [int[]]$Counts = @(0, 100, 1000, 10000),
    [int]$Runs = 4,
    [string]$OutDir = '.verify\bench\startup-sweep',
    [string]$RepoRoot = '',
    [string]$ElectronExe = '',
    [string]$TauriExe = 'src-tauri\target\release\mailshelf.exe',
    [int]$BasePort = 9600
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrEmpty($RepoRoot)) {
    if ($PSScriptRoot) { $RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot) } else { $RepoRoot = (Get-Location).Path }
}
Set-Location $RepoRoot
if (-not $ElectronExe) { $ElectronExe = '.worktrees\electron-baseline\release\win-unpacked\MailShelf.exe' }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$outFull = (Resolve-Path $OutDir).Path

function Kill-Tree([int]$Root) {
    $all = Get-CimInstance Win32_Process
    $byParent = @{}
    foreach ($x in $all) { $pp = [int]$x.ParentProcessId; if (-not $byParent.ContainsKey($pp)) { $byParent[$pp] = @() }; $byParent[$pp] += [int]$x.ProcessId }
    $seen = New-Object 'System.Collections.Generic.HashSet[int]'
    $q = New-Object System.Collections.Queue; $q.Enqueue($Root); $order = @()
    while ($q.Count) { $cur = [int]$q.Dequeue(); if (-not $seen.Add($cur)) { continue }; $order += $cur; if ($byParent.ContainsKey($cur)) { foreach ($c in $byParent[$cur]) { $q.Enqueue($c) } } }
    for ($i = $order.Count - 1; $i -ge 0; $i--) { Stop-Process -Id $order[$i] -Force -ErrorAction SilentlyContinue }
}

# Single measured launch against an existing profile. Returns the milestone object.
function Invoke-Launch {
    param($App, $Exe, [string]$Profile, [int]$Port, [string]$Base)
    $env:MAILSHELF_DATA_DIR = $Profile
    Set-Item env:WEBVIEW2_USER_DATA_FOLDER -Value (Join-Path $Profile 'webview2') -ErrorAction SilentlyContinue
    Set-Item env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -Value "--remote-debugging-port=$Port" -ErrorAction SilentlyContinue

    $cliArgs = @()
    if ($App -eq 'electron') { $cliArgs = @("--user-data-dir=$Profile", '--no-first-run', "--remote-debugging-port=$Port") }

    $profOut = Join-Path $Base "profile.json"
    if (Test-Path $profOut) { Remove-Item $profOut -Force }
    $t0 = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    if ($cliArgs.Count -eq 0) { $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -PassThru }
    else { $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -ArgumentList $cliArgs -PassThru }

    $node = Start-Process -FilePath 'node' -PassThru -NoNewWindow `
        -ArgumentList @((Join-Path $RepoRoot 'scripts\bench\startup-profile.mjs'), '--port', "$Port", '--t0', "$t0", '--timeout', '60000') `
        -RedirectStandardOutput $profOut

    $windowShownMs = $null
    $dl = [DateTimeOffset]::UtcNow.AddSeconds(60)
    while ([DateTimeOffset]::UtcNow -lt $dl) {
        Start-Sleep -Milliseconds 10; $p.Refresh()
        if ($p.HasExited) { break }
        if ($p.MainWindowHandle -ne 0) { $windowShownMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - $t0; break }
    }
    if ($null -eq $windowShownMs) { Kill-Tree $p.Id; throw "$App window never appeared" }

    $ndl = [DateTimeOffset]::UtcNow.AddSeconds(65)
    while (-not $node.HasExited -and [DateTimeOffset]::UtcNow -lt $ndl) { Start-Sleep -Milliseconds 50; $node.Refresh() }
    Stop-Process -Id $node.Id -Force -ErrorAction SilentlyContinue
    Kill-Tree $p.Id
    Start-Sleep -Milliseconds 400   # let the process tree fully exit

    $prof = $null
    if (Test-Path $profOut) { $raw = (Get-Content $profOut -Raw -ErrorAction SilentlyContinue); if ($raw) { try { $prof = $raw.Trim() | ConvertFrom-Json } catch { } } }
    [pscustomobject]@{
        app             = $App
        window_shown_ms = $windowShownMs
        target_ms       = if ($prof) { $prof.target_ms } else { $null }
        fcp_ms          = if ($prof) { $prof.fcp_ms } else { $null }
        dom_ms          = if ($prof) { $prof.dom_ms } else { $null }
        interactive_ms  = if ($prof) { $prof.interactive_ms } else { $null }
        load_event_ms   = if ($prof) { $prof.load_event_ms } else { $null }
        resp_start_ms   = if ($prof -and $prof.nav) { [math]::Round($prof.nav.response_start_ms, 0) } else { $null }
        stage           = if ($prof) { $prof.stage } else { 'no-output' }
        resources       = if ($prof) { $prof.resources } else { @() }
    }
}

$results = @()
foreach ($count in $Counts) {
    foreach ($app in @(
        @{ name = 'electron'; exe = $ElectronExe; seed = ".verify\bench\electron-seeds\$count" },
        @{ name = 'tauri';    exe = $TauriExe;    seed = ".verify\bench\tauri-seeds\$count" }
    )) {
        # One persistent profile for this app+count; reused across all Runs.
        $base = Join-Path $outFull "$($app.name)-$count"
        $profile = Join-Path $base 'profile'
        if (Test-Path $base) { Remove-Item -Recurse -Force $base -ErrorAction SilentlyContinue }
        New-Item -ItemType Directory -Force -Path $profile | Out-Null
        Get-ChildItem (Join-Path $RepoRoot $app.seed) | Copy-Item -Destination $profile -Recurse -Force

        for ($run = 1; $run -le $Runs; $run++) {
            # Sequential launches; only two apps need distinct ports per run.
            # (Must stay < 65535, so never scale the offset by the account count.)
            $port = $BasePort + ($run * 4) + $(if ($app.name -eq 'electron') { 0 } else { 1 })
            $r = Invoke-Launch $app.name $app.exe $profile $port $base
            $phase = if ($run -eq 1) { 'cold' } else { 'warm' }
            $r | Add-Member -NotePropertyName accounts -NotePropertyValue $count
            $r | Add-Member -NotePropertyName phase -NotePropertyValue $phase
            $r | Add-Member -NotePropertyName run -NotePropertyValue $run
            $results += $r
            Write-Host ("{0,-8} N={1,-6} {2,-4} win={3,-6} target={4,-6} fcp={5,-6} load={6,-6} inter={7,-6} resp={8,-6} [{9}]" -f `
                $r.app, $count, $phase, $r.window_shown_ms, $r.target_ms, $r.fcp_ms, $r.load_event_ms, $r.interactive_ms, $r.resp_start_ms, $r.stage)
        }
        Start-Sleep -Seconds 1
    }
}

$results | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $outFull 'sweep.json') -Encoding UTF8
Remove-Item Env:MAILSHELF_DATA_DIR, Env:WEBVIEW2_USER_DATA_FOLDER, Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
Write-Host "saved -> $outFull\sweep.json"
