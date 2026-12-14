# MailShelf §1 idle-CPU probe (re-verification after the first benchmark).
#
# Goals from the release-verification request:
#   * 60 s stabilisation after the window is shown, THEN a 120 s measurement,
#   * count the FULL process tree (main + GPU + renderer + WebView2/Chromium
#     helpers),
#   * measure the window both OPEN (foreground/visible) and MINIMISED,
#   * name the single largest-CPU process so the cause can be pinned down,
#   * at least 5 repetitions, medians computed by the caller.
#
# It launches the real shipped binaries against the isolated, seeded 10k-account
# profiles used by the ops benchmark; the real user profile is never touched.
#
# Usage (one app per call so it fits inside one terminal timeout):
#   powershell -ExecutionPolicy Bypass -File scripts\bench\idle-cpu-probe.ps1 `
#     -App tauri -Runs 5 -StabilizeSeconds 60 -MeasureSeconds 120
#
# Output: .verify\bench\idle-<App>.json  (array of run objects)

param(
    [Parameter(Mandatory)][ValidateSet('electron', 'tauri')][string]$App,
    [int]$Runs = 5,
    [int]$StabilizeSeconds = 60,
    [int]$MeasureSeconds = 120,
    [string]$RepoRoot = '',
    [string]$Exe = '',
    [string]$Seed = ''
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrEmpty($RepoRoot)) {
    if ($PSScriptRoot) { $RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot) }
    else { $RepoRoot = (Get-Location).Path }
}
Set-Location $RepoRoot
$cores = [int][string]$env:NUMBER_OF_PROCESSORS

if ([string]::IsNullOrEmpty($Exe)) {
    if ($App -eq 'electron') { $Exe = '.worktrees\electron-baseline\release\win-unpacked\MailShelf.exe' }
    else { $Exe = 'src-tauri\target\release\mailshelf.exe' }
}
if ([string]::IsNullOrEmpty($Seed)) {
    if ($App -eq 'electron') { $Seed = '.verify\bench\electron-data\r1' }
    else { $Seed = '.verify\bench\tauri-data\r1' }
}

if (-not ('Native.Win' -as [type])) {
    Add-Type -Name Win -Namespace Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
'@
}

# Collect every descendant PID of a root (BFS) by reading the whole process list
# once per call — cheaper and simpler than per-node CIM filters.
function Get-TreeIds($RootId) {
    $all = Get-CimInstance Win32_Process
    $byParent = @{}
    foreach ($x in $all) {
        $pp = [int]$x.ParentProcessId
        if (-not $byParent.ContainsKey($pp)) { $byParent[$pp] = @() }
        $byParent[$pp] += [int]$x.ProcessId
    }
    $seen = New-Object 'System.Collections.Generic.HashSet[int]'
    $queue = New-Object System.Collections.Queue
    $queue.Enqueue([int]$RootId)
    while ($queue.Count) {
        $cur = [int]$queue.Dequeue()
        if ($seen.Add($cur) -and $byParent.ContainsKey($cur)) {
            foreach ($c in $byParent[$cur]) { $queue.Enqueue($c) }
        }
    }
    return ,$seen
}

# Snapshot per-pid cpu (100 ns) + name for the tree. Returns two hashtables.
function Get-TreeCpu($RootId) {
    $ids = Get-TreeIds $RootId
    $cpu = @{}
    $name = @{}
    $all = Get-CimInstance Win32_Process
    foreach ($x in $all) {
        $id = [int]$x.ProcessId
        if ($ids.Contains($id)) {
            $c = [double]0
            if ($null -ne $x.UserModeTime) { $c += [double]$x.UserModeTime }
            if ($null -ne $x.KernelModeTime) { $c += [double]$x.KernelModeTime }
            $cpu[$id] = $c
            $name[$id] = $x.Name
        }
    }
    return @{ cpu = $cpu; name = $name }
}

function Measure-State($Proc, [string]$StateName, [bool]$Minimize, [int]$Meas, [int]$Cores) {
    if ($Minimize) {
        [Native.Win]::ShowWindow($Proc.MainWindowHandle, 6) | Out-Null   # SW_MINIMIZE
        Start-Sleep -Seconds 5
        if (-not [Native.Win]::IsIconic($Proc.MainWindowHandle)) { Write-Warning "($App) could not minimise for $StateName" }
    }
    $base = Get-TreeCpu $Proc.Id
    $t0 = Get-Date
    Start-Sleep -Seconds $Meas
    $wallMs = ((Get-Date) - $t0).TotalMilliseconds
    $end = Get-TreeCpu $Proc.Id

    $perName = @{}
    $total100 = [double]0
    foreach ($id in $end.cpu.Keys) {
        $b = 0
        if ($base.cpu.ContainsKey($id)) { $b = $base.cpu[$id] }
        $d = $end.cpu[$id] - $b
        if ($d -lt 0) { $d = 0 }
        $total100 += $d
        $nm = $end.name[$id]
        if (-not $perName.ContainsKey($nm)) { $perName[$nm] = [double]0 }
        $perName[$nm] += $d
    }
    $toPct = { param($v100) [math]::Round(($v100 / 10000) / $wallMs / $Cores * 100, 3) }

    $topName = ''; $topVal = [double](-1)
    foreach ($k in $perName.Keys) { if ($perName[$k] -gt $topVal) { $topVal = $perName[$k]; $topName = $k } }

    $perPct = @{}
    foreach ($k in $perName.Keys) { $perPct[$k] = & $toPct $perName[$k] }

    return [pscustomobject]@{
        state        = $StateName
        tree_cpu_pct = (& $toPct $total100)
        top_process  = $topName
        top_cpu_pct  = (& $toPct $topVal)
        per_process  = $perPct
    }
}

$results = @()
for ($i = 1; $i -le $Runs; $i++) {
    $dir = ".verify\bench\idle-$App-run$i"
    $profile = Join-Path $dir 'profile'
    $wv2 = Join-Path $profile 'webview2'
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force -Path $profile | Out-Null
    Get-ChildItem $Seed | Copy-Item -Destination $profile -Recurse -Force
    Remove-Item -Force (Join-Path $profile 'bench-export.json') -ErrorAction SilentlyContinue

    $env:MAILSHELF_DATA_DIR = (Join-Path $RepoRoot $profile)
    Set-Item env:WEBVIEW2_USER_DATA_FOLDER -Value (Join-Path $RepoRoot $wv2) -ErrorAction SilentlyContinue

    if ($App -eq 'electron') {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -PassThru `
            -ArgumentList @("--user-data-dir=$(Join-Path $RepoRoot $profile)", '--no-first-run')
    } else {
        $p = Start-Process -FilePath (Join-Path $RepoRoot $Exe) -PassThru
    }

    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 100
        $p.Refresh()
        if ($p.MainWindowHandle -ne 0 -or $p.HasExited) { break }
    }
    if ($p.HasExited -or $p.MainWindowHandle -eq 0) { throw "$App run ${i}: window never appeared" }

    Write-Host "($App) run ${i}: stabilising ${StabilizeSeconds}s..."
    Start-Sleep -Seconds $StabilizeSeconds
    $open = Measure-State $p 'open' $false $MeasureSeconds $cores
    Write-Host ("($App) run {0} OPEN: tree {1}% cpu, top {2} {3}%" -f $i, $open.tree_cpu_pct, $open.top_process, $open.top_cpu_pct)
    $min = Measure-State $p 'minimized' $true $MeasureSeconds $cores
    Write-Host ("($App) run {0} MIN : tree {1}% cpu, top {2} {3}%" -f $i, $min.tree_cpu_pct, $min.top_process, $min.top_cpu_pct)

    $results += [pscustomobject]@{ run = $i; app = $App; cores = $cores; open = $open; minimized = $min }
    foreach ($id in (Get-TreeIds $p.Id)) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    Start-Sleep -Seconds 3
}

$out = ".verify\bench\idle-$App.json"
ConvertTo-Json -Depth 6 $results | Set-Content $out -Encoding UTF8
Write-Host "saved -> $out"
