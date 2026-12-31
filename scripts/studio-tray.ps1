# Nightmare Studio system-tray controller.
# Starts API (:8000), Web UI (:3001) and MCP (:8200) with no console window,
# then lives in the system tray. Launch via scripts\studio-tray.vbs (double-click).

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

$studioRoot = Split-Path -Parent $PSScriptRoot
$rustBin = Join-Path $studioRoot "target\release\nightmare-studio.exe"
$wasmDist = Join-Path $studioRoot "crates\studio-web\dist"
$logDir = Join-Path $studioRoot "logs"
if (-not (Test-Path $logDir)) { New-Item -ItemType Directory -Path $logDir | Out-Null }

$services = @(
    @{ Name = "api"; Args = "serve --host 127.0.0.1 --port 8000"; Port = 8000 }
    @{ Name = "web"; Args = "web --host 127.0.0.1 --port 3001 --dist `"$wasmDist`" --api-url http://127.0.0.1:8000"; Port = 3001 }
    @{ Name = "mcp"; Args = "mcp --host 127.0.0.1 --port 8200"; Port = 8200 }
)

function Test-PortListening([int]$Port) {
    try {
        $c = Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction Stop
        return [bool]$c
    } catch { return $false }
}

function Start-StudioService($svc) {
    if (Test-PortListening $svc.Port) { return }
    if (-not (Test-Path $rustBin)) { throw "Missing release binary: $rustBin (run cargo build --release --bin nightmare-studio)" }
    $outLog = Join-Path $logDir ($svc.Name + ".out.log")
    $errLog = Join-Path $logDir ($svc.Name + ".err.log")
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = "cmd.exe"
    $psi.Arguments = '/s /c ""' + $rustBin + '" ' + $svc.Args + ' 1>"' + $outLog + '" 2>"' + $errLog + '""'
    $psi.WorkingDirectory = $studioRoot
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    [System.Diagnostics.Process]::Start($psi) | Out-Null
}

function Stop-StudioServices {
    foreach ($svc in $services) {
        try {
            Get-NetTCPConnection -State Listen -LocalPort $svc.Port -ErrorAction Stop |
                Select-Object -ExpandProperty OwningProcess -Unique |
                ForEach-Object { Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue }
        } catch {}
    }
}

function Open-Studio {
    Start-Process "http://127.0.0.1:3001/schedule"
}

# Single instance: one tray icon per user session.
$mutex = New-Object System.Threading.Mutex($false, "Local\NightmareStudioTray")
if (-not $mutex.WaitOne(0)) { exit 0 }

foreach ($svc in $services) {
    try { Start-StudioService $svc } catch { [System.Windows.Forms.MessageBox]::Show($_.Exception.Message, "Nightmare Studio") | Out-Null }
}

$icon = $null
$icoPath = Join-Path $studioRoot "assets\icons\app.ico"
if (Test-Path $icoPath) {
    try { $icon = New-Object System.Drawing.Icon($icoPath, 32, 32) } catch {}
}
if (-not $icon) { try { $icon = [System.Drawing.Icon]::ExtractAssociatedIcon($rustBin) } catch {} }
if (-not $icon) { $icon = [System.Drawing.SystemIcons]::Application }

$menu = New-Object System.Windows.Forms.ContextMenuStrip
$itemOpen = $menu.Items.Add("Open Nightmare Studio")
$itemOpen.Add_Click({ Open-Studio })
$menu.Items.Add((New-Object System.Windows.Forms.ToolStripSeparator)) | Out-Null
$itemRestart = $menu.Items.Add("Restart services")
$itemRestart.Add_Click({
    Stop-StudioServices
    Start-Sleep -Milliseconds 800
    foreach ($s in $services) { try { Start-StudioService $s } catch {} }
})
$itemQuit = $menu.Items.Add("Quit (stop services)")
$itemQuit.Add_Click({
    Stop-StudioServices
    $tray.Visible = $false
    [System.Windows.Forms.Application]::Exit()
})

$tray = New-Object System.Windows.Forms.NotifyIcon
$tray.Icon = $icon
$tray.Text = "Nightmare Studio"
$tray.ContextMenuStrip = $menu
$tray.Visible = $true
$tray.Add_MouseClick({
    param($s, $e)
    if ($e.Button -eq [System.Windows.Forms.MouseButtons]::Left) { Open-Studio }
})
$tray.BalloonTipTitle = "Nightmare Studio"
$tray.BalloonTipText = "Running. Left-click to open, right-click for menu."
$tray.ShowBalloonTip(1500)

# Supervision: api/web/mcp are restarted automatically if they die.
$supervisor = New-Object System.Windows.Forms.Timer
$supervisor.Interval = 15000
$supervisor.Add_Tick({
    foreach ($s in $services) {
        try {
            if (-not (Test-PortListening $s.Port)) {
                Start-StudioService $s
                Add-Content -Path (Join-Path $logDir "tray.log") -Value ("{0} restarted {1} (port {2})" -f (Get-Date -Format o), $s.Name, $s.Port)
            }
        } catch {}
    }
})
$supervisor.Start()

[System.Windows.Forms.Application]::Run()
$supervisor.Stop()
$tray.Dispose()
