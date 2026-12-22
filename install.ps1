# Rig Hub installer for Windows:
#   irm https://raw.githubusercontent.com/SusieeTheLinuxUser/rig-hub/main/install.ps1 | iex
$ErrorActionPreference = 'Stop'
$repo = 'SusieeTheLinuxUser/rig-hub'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\RigHub'
$zip = Join-Path $env:TEMP 'rig-hub.zip'

Write-Host 'Downloading Rig Hub...'
Invoke-WebRequest "https://github.com/$repo/releases/latest/download/rig-hub-x86_64-windows.zip" -OutFile $zip
New-Item -ItemType Directory -Force -Path $dir | Out-Null
# Extract and validate into a staging dir first: a bad download must not touch the
# installed exe. A running rig-hub.exe cannot be overwritten or deleted (sharing
# violation), but it CAN be renamed — so a rerun over a running install moves the old
# exe aside and puts the new one in its place, restoring the old one if that fails.
$stage = Join-Path $env:TEMP 'rig-hub-extract'
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Expand-Archive $zip -DestinationPath $stage -Force
$new = Join-Path $stage 'rig-hub.exe'
if (-not (Test-Path $new)) { throw 'the download did not contain rig-hub.exe' }
Remove-Item $zip
$exe = Join-Path $dir 'rig-hub.exe'
$old = Join-Path $dir 'rig-hub.exe.old'
$moved = $false
if (Test-Path $exe) {
  Move-Item -Force $exe $old -ErrorAction SilentlyContinue
  $moved = -not (Test-Path $exe)
}
try {
  Move-Item -Force $new $exe
} catch {
  if ($moved) { Move-Item -Force $old $exe -ErrorAction SilentlyContinue }
  throw
}
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
# fails while the old version still runs; the next rerun cleans it up
Remove-Item $old -ErrorAction SilentlyContinue

$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'Rig Hub.lnk'
$s = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
$s.TargetPath = Join-Path $dir 'rig-hub.exe'
$s.Save()

Write-Host "Installed to $dir - find 'Rig Hub' in the Start menu."
Write-Host 'Headset support needs HeadsetControl: https://github.com/Sapd/HeadsetControl'
