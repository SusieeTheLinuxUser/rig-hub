# Rig Hub installer for Windows:
#   irm https://raw.githubusercontent.com/SusieeTheLinuxUser/rig-hub/main/install.ps1 | iex
# Wrapped so `iex` does not leak $ErrorActionPreference or installer variables into the session.
& {
$ErrorActionPreference = 'Stop'
$repo = 'SusieeTheLinuxUser/rig-hub'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\RigHub'
$zip = Join-Path $env:TEMP 'rig-hub.zip'

Write-Host 'Downloading Rig Hub...'
Invoke-WebRequest "https://github.com/$repo/releases/latest/download/rig-hub-x86_64-windows.zip" -OutFile $zip
New-Item -ItemType Directory -Force -Path $dir | Out-Null
# Extract and validate into a fresh staging folder INSIDE the install folder first (a
# bad download must not touch the installed exe, and a same-folder move is a rename).
# A running rig-hub.exe cannot be overwritten or deleted (sharing violation), but it
# CAN be renamed — so a rerun over a running install moves the old exe aside under a
# unique name (a later rerun can do the same while that copy still runs), puts the new
# one in its place, and restores the old one if the swap fails.
$stage = Join-Path $dir ('.rig-hub-stage-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $stage | Out-Null
try {
  Expand-Archive $zip -DestinationPath $stage -Force
  $new = Join-Path $stage 'rig-hub.exe'
  if (-not (Test-Path $new)) { throw 'the download did not contain rig-hub.exe' }
  $exe = Join-Path $dir 'rig-hub.exe'
  if (Test-Path $exe) {
    $old = Join-Path $dir ('rig-hub.exe.old-' + [guid]::NewGuid().ToString('N'))
    Move-Item -Force $exe $old -ErrorAction SilentlyContinue
    if (Test-Path $exe) { throw 'could not move the installed rig-hub.exe aside' }
    try {
      Move-Item -Force $new $exe
    } catch {
      Move-Item -Force $old $exe -ErrorAction SilentlyContinue # put the old one back
      throw
    }
  } else {
    Move-Item -Force $new $exe
  }
} finally {
  Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}
Remove-Item $zip -ErrorAction SilentlyContinue
# Clean up leftover moved-aside copies from earlier runs. One whose process is still
# running cannot be deleted — that is the old version still going, so say so.
$stillRunning = $false
foreach ($f in @(Get-ChildItem $dir -Filter 'rig-hub.exe.old-*' -File -ErrorAction SilentlyContinue)) {
  try { Remove-Item $f.FullName -ErrorAction Stop } catch { $stillRunning = $true }
}
if ($stillRunning) {
  Write-Host 'The old version is still running. Quit it from the tray before opening the new one.'
}

$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'Rig Hub.lnk'
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$s.TargetPath = Join-Path $dir 'rig-hub.exe'
$s.Save()

Write-Host "Installed to $dir - find 'Rig Hub' in the Start menu."
Write-Host 'Headset support needs HeadsetControl: https://github.com/Sapd/HeadsetControl'
}
