# Unpacks the zip, opens Agent Hub as a user does, and checks that its window comes up and stays,
# that opening it again goes to the one that runs, and that closing it ends it. Leaves a
# screenshot and the app's log in the folder given.
#
#   scripts/check-windows-start.ps1 <zip> <folder>
param([Parameter(Mandatory)][string]$Zip, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'

New-Item -ItemType Directory -Force $Out | Out-Null
$unpacked = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid())
Expand-Archive $Zip $unpacked
$launcher = (Get-ChildItem $unpacked -Recurse -Filter 'Agent Hub.exe').FullName

function Get-App { Get-Process agent-hub -ErrorAction SilentlyContinue | Where-Object MainWindowHandle -ne 0 }
function Save-Log { Get-ChildItem "$HOME/.local/state/agent-hub/logs" -File -ErrorAction SilentlyContinue | Copy-Item -Destination $Out }
function Stop-Check([string]$Why) {
    Get-Process agent-hub -ErrorAction SilentlyContinue | Format-Table Id, MainWindowTitle, MainWindowHandle | Out-Host
    Save-Log
    Get-ChildItem $Out -File -Exclude *.png | Get-Content | Select-Object -Last 60 | Out-Host
    throw $Why
}

Start-Process $launcher
$deadline = (Get-Date).AddSeconds(60)
while (-not ($app = Get-App)) {
    if ((Get-Date) -gt $deadline) { Stop-Check 'No window within 60 s' }
    Start-Sleep -Milliseconds 500
}
"Window '$($app.MainWindowTitle)' of process $($app.Id)"
Start-Sleep 30

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
$shot = New-Object Drawing.Bitmap $screen.Width, $screen.Height
[Drawing.Graphics]::FromImage($shot).CopyFromScreen($screen.Location, [Drawing.Point]::Empty, $screen.Size)
$shot.Save((Join-Path $Out 'started.png'))
if ($app.HasExited) { Stop-Check "It ended by itself with $($app.ExitCode)" }
if (-not $app.Responding) { Stop-Check "It doesn't respond" }

Start-Process $launcher
Start-Sleep 5
if (@(Get-Process agent-hub).Count -ne 1) { Stop-Check 'Opened again, it runs twice' }

$app.CloseMainWindow() | Out-Null
if (-not $app.WaitForExit(20000)) { Stop-Check 'It still runs 20 s after its window was closed' }
Save-Log
'It started, stayed up for 30 s, was opened once only, and closed'
