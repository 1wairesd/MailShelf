$ErrorActionPreference = 'Stop'
$RepoRoot = (Get-Location).Path
$TauriExe = 'src-tauri\target\release\mailshelf.exe'
$Seed = '.verify\bench\tauri-seeds\1000'
$Base = '.verify\bench\warmtest'
if (Test-Path $Base) { Remove-Item -Recurse -Force $Base }
New-Item -ItemType Directory -Force -Path $Base | Out-Null
$profile = Join-Path $Base 'profile'
New-Item -ItemType Directory -Force -Path $profile | Out-Null
Get-ChildItem (Join-Path $RepoRoot $Seed) | Copy-Item -Destination $profile -Recurse -Force
$env:MAILSHELF_DATA_DIR = $profile

function Kill-Tree([int]$Root) {
    $all = Get-CimInstance Win32_Process; $byParent = @{}
    foreach ($x in $all) { $pp = [int]$x.ParentProcessId; if (-not $byParent.ContainsKey($pp)) { $byParent[$pp] = @() }; $byParent[$pp] += [int]$x.ProcessId }
    $seen = New-Object 'System.Collections.Generic.HashSet[int]'
    $q = New-Object System.Collections.Queue; $q.Enqueue($Root); $order = @()
    while ($q.Count) { $cur = [int]$q.Dequeue(); if (-not $seen.Add($cur)) { continue }; $order += $cur; if ($byParent.ContainsKey($cur)) { foreach ($c in $byParent[$cur]) { $q.Enqueue($c) } } }
    for ($i = $order.Count - 1; $i -ge 0; $i--) { Stop-Process -Id $order[$i] -Force -ErrorAction SilentlyContinue }
}

function Run-One([int]$Port, [string]$Tag) {
    Set-Item env:WEBVIEW2_USER_DATA_FOLDER -Value (Join-Path $profile 'webview2') -ErrorAction SilentlyContinue
    Set-Item env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -Value "--remote-debugging-port=$Port" -ErrorAction SilentlyContinue
    $profOut = Join-Path $Base "prof-$Tag.json"
    $t0 = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $p = Start-Process -FilePath (Join-Path $RepoRoot $TauriExe) -PassThru
    $node = Start-Process -FilePath 'node' -PassThru -NoNewWindow -ArgumentList @((Join-Path $RepoRoot 'scripts\bench\startup-profile.mjs'), '--port', "$Port", '--t0', "$t0", '--timeout', '60000') -RedirectStandardOutput $profOut
    $ndl = [DateTimeOffset]::UtcNow.AddSeconds(65)
    while (-not $node.HasExited -and [DateTimeOffset]::UtcNow -lt $ndl) { Start-Sleep -Milliseconds 50; $node.Refresh() }
    Stop-Process -Id $node.Id -Force -ErrorAction SilentlyContinue
    Kill-Tree $p.Id
    $r = Get-Content $profOut -Raw | ConvertFrom-Json
    Write-Host ("{0,-6} target={1,-6} to_launch={2,-6} resp_start={3,-7} fcp={4,-6} inter={5,-6}" -f $Tag, $r.target_ms, $r.timeorigin_launch_ms, [math]::Round($r.nav.response_start_ms,0), $r.fcp_ms, $r.interactive_ms)
}

Write-Host '--- run A (UDF created by setup on first launch) ---'
Run-One 9810 'A-cold'
Write-Host '--- run B (same UDF now warm) ---'
Run-One 9812 'B-warm'
Write-Host '--- run C (same UDF warm) ---'
Run-One 9814 'C-warm'
Remove-Item Env:MAILSHELF_DATA_DIR, Env:WEBVIEW2_USER_DATA_FOLDER, Env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue
