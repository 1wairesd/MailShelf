<#
.SYNOPSIS
  Launch MailShelf (Tauri) against a fully ISOLATED data directory and prove the
  run never touches the real user profile.

.DESCRIPTION
  Redirecting APPDATA/LOCALAPPDATA in a child environment does NOT redirect the
  Windows *known folders* that Tauri resolves via SHGetKnownFolderPath, so an
  env-only approach still writes to %APPDATA%\com.mailshelf.app. This script uses
  the app-level MAILSHELF_DATA_DIR seam instead, and:

    1. snapshots the real profile dirs (Roaming/Local com.mailshelf.app),
    2. launches the exe with an isolated MAILSHELF_DATA_DIR (+ optional
       MAILSHELF_LEGACY_DIR synthetic fixture) and WEBVIEW2_USER_DATA_FOLDER,
    3. confirms the process is alive and the window has rendered,
    4. confirms the isolated dir received the runtime files,
    5. confirms the REAL profile dirs are unchanged,
    6. terminates the process.

  Nothing here modifies production behaviour: the env vars are unset for real
  users, so the app uses the normal known-folder path.

.PARAMETER Exe
  Path to mailshelf.exe. Defaults to the release build in this repo.

.PARAMETER DataDir
  Isolated data directory to use. Created fresh (removed first if present).
  Defaults to a timestamped folder under the system temp dir.

.PARAMETER LegacyDir
  Optional synthetic Electron userData dir to migrate from. When omitted the
  isolated launch migrates from nothing (empty profile) and NEVER reads the real
  %APPDATA%\MailShelf.

.PARAMETER Seconds
  How long to keep the window open before terminating. Default 8.

.EXAMPLE
  pwsh -File scripts/isolated-run.ps1
  pwsh -File scripts/isolated-run.ps1 -LegacyDir C:\fixtures\electron-mailshelf -Seconds 20
#>
[CmdletBinding()]
param(
  [string] $Exe = "",
  [string] $DataDir = "",
  [string] $LegacyDir = "",
  [int]    $Seconds = 8
)

$ErrorActionPreference = 'Stop'

# Resolve the default exe here rather than in the param() block: $PSScriptRoot is
# not guaranteed to be populated while parameter defaults are being evaluated.
if ([string]::IsNullOrWhiteSpace($Exe)) {
  $Exe = Join-Path $PSScriptRoot '..\src-tauri\target\release\mailshelf.exe'
}
if (-not (Test-Path $Exe)) { throw "Executable not found: $Exe" }

if ([string]::IsNullOrWhiteSpace($DataDir)) {
  $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
  $DataDir = Join-Path $env:TEMP "mailshelf-isolated-$stamp"
}
if (Test-Path $DataDir) { Remove-Item -Recurse -Force $DataDir }
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

# --- snapshot the real profile dirs -------------------------------------------
# We track FILES only (leaf items). The WebView2/tao framework may create an
# empty base folder for the app identifier at startup; that writes no user data.
# The guarantee we actually test is stricter than dir mtime: no user-data FILE
# and no EBWebView browser profile ever appears in the real Roaming/Local profile
# during an isolated run, and the profile is restored to its pre-run state.
function Get-FileSignature([string] $path) {
  if (-not (Test-Path $path)) { return @() }
  @(Get-ChildItem -Recurse -Force -File -ErrorAction SilentlyContinue $path |
      Sort-Object FullName |
      ForEach-Object { "{0}|{1}|{2}" -f $_.FullName, $_.Length, $_.LastWriteTimeUtc.ToString('o') })
}

# Null-safe set equality. Compare-Object rejects an empty collection as its
# ReferenceObject ("value is NULL"), which is exactly the healthy case here (the
# real profile has no files), so compare sorted, joined signatures instead.
function Test-SetEqual($a, $b) {
  $as = (@($a) | Sort-Object) -join "`n"
  $bs = (@($b) | Sort-Object) -join "`n"
  return ($as -eq $bs)
}

# Stop only THIS run's process tree. taskkill /T walks the child tree (mailshelf
# + its msedgewebview2 descendants) reliably, unlike a per-PID WMI recursion that
# can stall while WebView2 respawns helpers. Never a broad msedgewebview2 kill,
# which would disrupt the IDE that also uses WebView2.
function Stop-ProcessTree([int] $rootPid) {
  taskkill /PID $rootPid /T /F 2>&1 | Out-Null
}

$realRoam = Join-Path $env:APPDATA 'com.mailshelf.app'
$realLocal = Join-Path $env:LOCALAPPDATA 'com.mailshelf.app'
$existedRoamBefore = Test-Path $realRoam
$existedLocalBefore = Test-Path $realLocal
$beforeRoam = Get-FileSignature $realRoam
$beforeLocal = Get-FileSignature $realLocal

Write-Host "== MailShelf isolated runtime check ==" -ForegroundColor Cyan
Write-Host "exe        : $Exe"
Write-Host "isolated   : $DataDir"
Write-Host "legacy     : $(if ($LegacyDir) { $LegacyDir } else { '<none: empty profile>' })"
Write-Host "real roam  : $realRoam"
Write-Host "real local : $realLocal"
Write-Host ""

# --- launch with the isolation seam -------------------------------------------
$env:MAILSHELF_DATA_DIR = $DataDir
if ($LegacyDir) { $env:MAILSHELF_LEGACY_DIR = $LegacyDir }
$env:WEBVIEW2_USER_DATA_FOLDER = (Join-Path $DataDir 'webview2')

# Snapshot mailshelf PIDs that already exist so teardown can target ONLY the
# processes this run starts (never a pre-existing/real instance, never a broad
# msedgewebview2 kill that would disrupt the IDE).
$beforePids = @(Get-Process -Name mailshelf -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })

$proc = Start-Process -FilePath $Exe -PassThru
$aliveAfter = $false
$title = ""
# Poll fresh process objects for the window; bounded so this can never hang. A
# cached [System.Diagnostics.Process] can wedge on MainWindowHandle, hence the
# per-iteration Get-Process.
for ($i = 0; $i -lt 12; $i++) {
  $p = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
  if ($null -eq $p) { break }
  if ($p.MainWindowHandle -ne 0 -or -not [string]::IsNullOrWhiteSpace($p.MainWindowTitle)) {
    $aliveAfter = $true; $title = $p.MainWindowTitle; break
  }
  Start-Sleep -Milliseconds 700
}
# Optional bounded dwell so a human can watch the isolated window before teardown.
if ($Seconds -gt 0) { Start-Sleep -Seconds ([Math]::Min($Seconds, 60)) }
$stillRunning = [bool](Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)

# --- verify isolated dir received the runtime files ---------------------------
Start-Sleep -Milliseconds 600
$gotDb     = Test-Path (Join-Path $DataDir 'mailshelf.db')
$gotKey    = Test-Path (Join-Path $DataDir 'master.key')
$gotMarker = Test-Path (Join-Path $DataDir 'migration.marker')
$gotWv2    = Test-Path (Join-Path $DataDir 'webview2')

# --- restore the real profile to its exact pre-run state ----------------------
# Remove the base app folder ONLY if this run created it AND it holds no files,
# so an isolated test never leaves a footprint. A folder that already existed, or
# that contains any file, is left strictly untouched (protects real installs).
function Clear-AutoCreatedBaseDir([string] $path, [bool] $existedBefore) {
  if ($existedBefore -or -not (Test-Path $path)) { return }
  if (-not (Get-ChildItem -Recurse -Force -File -ErrorAction SilentlyContinue $path)) {
    Remove-Item -Recurse -Force $path -ErrorAction SilentlyContinue
  }
}

$realEB = Test-Path (Join-Path $realLocal 'EBWebView')
$realFilesRoam = @(Get-ChildItem -Recurse -Force -File -ErrorAction SilentlyContinue $realRoam).Count
$realFilesLocal = @(Get-ChildItem -Recurse -Force -File -ErrorAction SilentlyContinue $realLocal).Count
Clear-AutoCreatedBaseDir $realRoam $existedRoamBefore
Clear-AutoCreatedBaseDir $realLocal $existedLocalBefore

# --- verify no real-profile data was touched or left behind -------------------
$afterRoam = Get-FileSignature $realRoam
$afterLocal = Get-FileSignature $realLocal
$roamUnchanged = Test-SetEqual $beforeRoam $afterRoam
$localUnchanged = Test-SetEqual $beforeLocal $afterLocal
$dataUntouched = ($realFilesRoam -eq $beforeRoam.Count) -and ($realFilesLocal -eq $beforeLocal.Count) -and (-not $realEB)

# --- tear down ----------------------------------------------------------------
# Kill exactly the processes this run started: the launched PID tree plus any
# mailshelf process that appeared during the run (e.g. a single-instance handoff
# to a different PID), never the pre-existing set. taskkill /T walks the WebView2
# descendants. Idempotent if the process already exited.
$newPids = @(Get-Process -Name mailshelf -ErrorAction SilentlyContinue |
             ForEach-Object { $_.Id } | Where-Object { $beforePids -notcontains $_ })
if ($proc) { $newPids += $proc.Id }
foreach ($kpid in ($newPids | Select-Object -Unique)) { Stop-ProcessTree ([int]$kpid) }
Remove-Item Env:\MAILSHELF_DATA_DIR -ErrorAction SilentlyContinue
Remove-Item Env:\MAILSHELF_LEGACY_DIR -ErrorAction SilentlyContinue
Remove-Item Env:\WEBVIEW2_USER_DATA_FOLDER -ErrorAction SilentlyContinue

# --- report -------------------------------------------------------------------
Write-Host "-- results --" -ForegroundColor Cyan
Write-Host ("window rendered        : {0} (title='{1}')" -f $aliveAfter, $title)
Write-Host ("process stayed alive   : {0}" -f $stillRunning)
Write-Host ("isolated mailshelf.db  : {0}" -f $gotDb)
Write-Host ("isolated master.key    : {0}" -f $gotKey)
Write-Host ("isolated migrate marker: {0}" -f $gotMarker)
Write-Host ("isolated webview2 dir  : {0}" -f $gotWv2)
Write-Host ("real EBWebView leaked    : {0}" -f $realEB)
Write-Host ("real files untouched     : {0}" -f $dataUntouched)
Write-Host ("REAL Roaming restored    : {0}" -f $roamUnchanged)
Write-Host ("REAL Local   restored    : {0}" -f $localUnchanged)
Write-Host ("isolated dir kept at   : $DataDir" )

$ok = $stillRunning -and $aliveAfter -and $gotDb -and $gotKey -and $gotMarker -and $gotWv2 `
  -and (-not $realEB) -and $dataUntouched -and $roamUnchanged -and $localUnchanged
Write-Host ""
if ($ok) {
  Write-Host "PASS: the app ran an isolated profile and did not touch the real user data." -ForegroundColor Green
  exit 0
} else {
  Write-Host "FAIL: see checks above." -ForegroundColor Red
  exit 1
}
