# Install Noosync for the current user on Windows (no administrator needed).
#
#   powershell -ExecutionPolicy Bypass -File install-windows.ps1 [-Source DIR] [-Target DIR]
#
# * Copies noosyncd.exe, noosync.exe and noosync-desktop.exe to -Target
#   (default C:\noosync).
# * Starts the agent at every logon, hidden, in the user's session (input
#   hooks, screen capture and sound need the interactive session), via the
#   per-user Run key.
# * Adds a Start menu shortcut for the app.
# * Restarts the agent now.
param(
  [string]$Source = $PSScriptRoot,
  [string]$Target = "C:\noosync"
)
$ErrorActionPreference = "Stop"

New-Item -ItemType Directory -Force -Path $Target | Out-Null
$exes = "noosyncd.exe", "noosync.exe", "noosync-desktop.exe"
foreach ($e in $exes) {
  if (-not (Test-Path (Join-Path $Source $e))) { throw "missing $e in $Source" }
}

# Stop the running agent so its file can be replaced.
$cli = Join-Path $Target "noosync.exe"
if (Test-Path $cli) {
  # Not running is fine; a native command's stderr must not stop the script.
  $ErrorActionPreference = "Continue"
  & $cli shutdown *> $null
  $ErrorActionPreference = "Stop"
  Start-Sleep -Seconds 2
}
Get-Process noosyncd -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq (Join-Path $Target "noosyncd.exe") } | Stop-Process -Force -ErrorAction SilentlyContinue

foreach ($e in $exes) {
  $src = Join-Path $Source $e
  $dst = Join-Path $Target $e
  if ((Resolve-Path $src).Path -ne $dst) { Copy-Item -Force $src $dst }
}

# Hidden launcher: no console window at logon; log appended to agent.log.
$cmd = Join-Path $Target "run-agent.cmd"
Set-Content -Encoding ASCII -Path $cmd -Value @"
@echo off
set RUST_LOG=info
cd /d "$Target"
noosyncd.exe >> "$Target\agent.log" 2>&1
"@
$vbs = Join-Path $Target "start-hidden.vbs"
Set-Content -Encoding ASCII -Path $vbs -Value "CreateObject(""WScript.Shell"").Run """"""$cmd"""""", 0, False"

Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "NoosyncAgent" -Value "wscript.exe `"$vbs`""

# Start menu shortcut for the app.
$lnk = Join-Path ([Environment]::GetFolderPath("Programs")) "Noosync.lnk"
$sh = New-Object -ComObject WScript.Shell
$s = $sh.CreateShortcut($lnk)
$s.TargetPath = Join-Path $Target "noosync-desktop.exe"
$s.WorkingDirectory = $Target
$s.Save()

# Started through Explorer so the agent runs at the user's normal level even
# when this script runs elevated (as it does at logon). An elevated agent or
# app would not accept files dragged from normal windows.
Start-Process explorer.exe -ArgumentList "`"$vbs`""
Start-Sleep -Seconds 4
$ErrorActionPreference = "Continue"
& $cli status
Write-Output "Installed. The agent starts at every logon; the app is in the Start menu as Noosync."
