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
  [string] $Exe = (Join-Path $PSScriptRoot '..\src-tauri\target\release\mailshelf.exe'),
  [string] $DataDir = "",
  [string] $LegacyDir = "",
  [int]    $Seconds = 8
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Exe)) { throw "Executable not found: $Exe" }

if ([string]::IsNullOrWhiteSpace($DataDir)) {
  $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
  $DataDir = Join-Path $env:TEMP "mailshelf-isolated-$stamp"
}
if (Test-Path $DataDir) { Remove-Item -Recurse -Force $DataDir }
New-Item -ItemType Directory -Force -Path $DataDir | Out-Null

# --- snapshot the real profile dirs -------------------------------------------
function Get-DirSignature([string] $path) {
  if (-not (Test-Path $path)) { return "<absent>" }
  $items = Get-ChildItem -Recurse -Force -ErrorAction SilentlyContinue $path |
    Sort-Object FullName |
    ForEach-Object { "{0}|{1}|{2}" -f $_.FullName, $_.Length, $_.LastWriteTimeUtc.ToString('o') }
  return ($items -join "`n")
}

$realRoam = Join-Path $env:APPDATA 'com.mailshelf.app'
$realLocal = Join-Path $env:LOCALAPPDATA 'com.mailshelf.app'
$beforeRoam = Get-DirSignature $realRoam
$beforeLocal = Get-DirSignature $realLocal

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

$proc = Start-Process -FilePath $Exe -PassThru
$aliveAfter = $false
$title = ""
$deadline = (Get-Date).AddSeconds($Seconds)
while ((Get-Date) -lt $deadline) {
  Start-Sleep -Milliseconds 400
  $proc.Refresh()
  if ($proc.HasExited) { break }
  if ($proc.MainWindowHandle -ne 0) { $aliveAfter = $true; $title = $proc.MainWindowTitle; break }
}
$proc.Refresh()

$stillRunning = -not $proc.HasExited

# --- verify isolated dir received the runtime files ---------------------------
Start-Sleep -Milliseconds 600
$gotDb     = Test-Path (Join-Path $DataDir 'mailshelf.db')
$gotKey    = Test-Path (Join-Path $DataDir 'master.key')
$gotMarker = Test-Path (Join-Path $DataDir 'migration.marker')
$gotWv2    = Test-Path (Join-Path $DataDir 'webview2')

# --- verify the real profile dirs are unchanged -------------------------------
$afterRoam = Get-DirSignature $realRoam
$afterLocal = Get-DirSignature $realLocal
$roamUnchanged = ($beforeRoam -eq $afterRoam)
$localUnchanged = ($beforeLocal -eq $afterLocal)

# --- tear down ----------------------------------------------------------------
if ($stillRunning) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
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
Write-Host ("REAL Roaming unchanged : {0}" -f $roamUnchanged)
Write-Host ("REAL Local   unchanged : {0}" -f $localUnchanged)
Write-Host ("isolated dir kept at   : $DataDir" )

$ok = $stillRunning -and $aliveAfter -and $gotDb -and $gotKey -and $gotMarker -and $roamUnchanged -and $localUnchanged
Write-Host ""
if ($ok) {
  Write-Host "PASS: the app ran an isolated profile and did not touch the real user data." -ForegroundColor Green
  exit 0
} else {
  Write-Host "FAIL: see checks above." -ForegroundColor Red
  exit 1
}
