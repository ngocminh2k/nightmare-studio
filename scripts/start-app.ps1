<#
.SYNOPSIS
    Start the full Nightmare Studio application stack in one command (Rust default, -LegacyPython fallback):
      1. Backend API server (http://127.0.0.1:8000)
      2. Web Dashboard WASM (http://127.0.0.1:3001)
      3. MCP Server         (http://127.0.0.1:8200)

.EXAMPLE
    .\scripts\start-app.ps1
    .\scripts\start-app.ps1 -NoBrowser
    .\scripts\start-app.ps1 -LegacyPython
#>
param(
    [switch]$NoBrowser,
    [switch]$SkipMcp,
    [switch]$LegacyPython
)

$ErrorActionPreference = "Stop"
$studioRoot = Split-Path -Parent $PSScriptRoot
$webRoot = Join-Path $studioRoot "web"
$logDir = Join-Path $studioRoot "logs"
$rustBin = Join-Path $studioRoot "target\release\nightmare-studio.exe"
$wasmDist = Join-Path $studioRoot "crates\studio-web\dist"
if (-not (Test-Path $logDir)) {
    New-Item -ItemType Directory -Path $logDir | Out-Null
}

function Test-PortListening([int]$Port) {
    try {
        $conn = New-Object System.Net.Sockets.TcpClient
        $ar = $conn.BeginConnect("127.0.0.1", $Port, $null, $null)
        $ok = $ar.AsyncWaitHandle.WaitOne(250, $false)
        if ($ok -and $conn.Connected) {
            $conn.EndConnect($ar)
            $conn.Close()
            return $true
        }
        $conn.Close()
    } catch {}
    return $false
}

function Start-StudioProcess([string]$Name, [string]$Arguments) {
    $outLog = Join-Path $logDir "$Name.out.log"
    $errLog = Join-Path $logDir "$Name.err.log"
    # Win32_Process.Create = fully detached process without a console window:
    # closing this terminal never kills the service; cmd /s writes raw stdout/stderr to logs.
    $cmdLine = 'cmd /s /c ""' + $rustBin + '" ' + $Arguments + ' 1>"' + $outLog + '" 2>"' + $errLog + '""'
    $res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
        CommandLine      = $cmdLine
        CurrentDirectory = $studioRoot
    }
    if ($res.ReturnValue -ne 0) {
        throw "Failed to start $Name (Win32_Process.Create rc=$($res.ReturnValue))"
    }
    Write-Host ("[OK] Started {0} hidden (pid {1}), log: {2}" -f $Name, $res.ProcessId, $outLog) -ForegroundColor Green
}

if ($LegacyPython) {
    Write-Host "=== Starting Nightmare Studio App (Legacy Python + Next.js) ===" -ForegroundColor Cyan
    if (Test-PortListening 8000) {
        Write-Host "[OK] Backend API already running on http://127.0.0.1:8000" -ForegroundColor Green
    } else {
        Write-Host "[..] Starting FastAPI Backend on http://127.0.0.1:8000 ..." -ForegroundColor Yellow
        $apiCmd = "Set-Location '$studioRoot'; `$env:NIGHTMARE_TTS_MODE='story'; `$env:NIGHTMARE_WATCHDOG_ENABLED='1'; python -m uvicorn app.main:app --host 127.0.0.1 --port 8000"
        Start-Process powershell -ArgumentList @("-NoExit", "-Command", $apiCmd) -WindowStyle Minimized
    }
    if (Test-PortListening 3001) {
        Write-Host "[OK] Web UI already running on http://127.0.0.1:3001" -ForegroundColor Green
    } else {
        Write-Host "[..] Starting Next.js Web UI on http://127.0.0.1:3001 ..." -ForegroundColor Yellow
        $webCmd = "Set-Location '$webRoot'; `$env:NIGHTMARE_API_BASE_URL='http://127.0.0.1:8000'; npm run dev"
        Start-Process powershell -ArgumentList @("-NoExit", "-Command", $webCmd) -WindowStyle Minimized
    }
    if (-not $SkipMcp) {
        if (Test-PortListening 8200) {
            Write-Host "[OK] MCP Server already running on http://127.0.0.1:8200" -ForegroundColor Green
        } else {
            Write-Host "[..] Starting MCP Server on http://127.0.0.1:8200 ..." -ForegroundColor Yellow
            $mcpCmd = "Set-Location '$studioRoot'; python -m uvicorn app.mcp_server:app --host 127.0.0.1 --port 8200"
            Start-Process powershell -ArgumentList @("-NoExit", "-Command", $mcpCmd) -WindowStyle Minimized
        }
    }
} else {
    Write-Host "=== Starting Nightmare Studio App (Rust + Yew WASM) ===" -ForegroundColor Cyan
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
    if (Test-Path $cargoBin) {
        $env:PATH = "$cargoBin;$env:PATH"
    }
    if (-not (Test-Path $rustBin)) {
        Write-Host "[..] Release binary not found; building nightmare-studio.exe ..." -ForegroundColor Yellow
        Push-Location $studioRoot
        cargo build --release --bin nightmare-studio
        if ($LASTEXITCODE -ne 0) { Pop-Location; throw "Rust release build failed" }
        Pop-Location
    }
    if (-not (Test-Path (Join-Path $wasmDist "index.html"))) {
        Write-Host "[..] WASM bundle not found; running trunk build --release ..." -ForegroundColor Yellow
        Push-Location (Join-Path $studioRoot "crates\studio-web")
        trunk build --release
        if ($LASTEXITCODE -ne 0) { Pop-Location; throw "WASM trunk build failed" }
        Pop-Location
    }

    if (Test-PortListening 8000) {
        Write-Host "[OK] Rust API already running on http://127.0.0.1:8000" -ForegroundColor Green
    } else {
        Write-Host "[..] Starting Rust API on http://127.0.0.1:8000 (hidden) ..." -ForegroundColor Yellow
        Start-StudioProcess "api" "serve --host 127.0.0.1 --port 8000"
    }

    if (Test-PortListening 3001) {
        Write-Host "[OK] Rust Web UI already running on http://127.0.0.1:3001" -ForegroundColor Green
    } else {
        Write-Host "[..] Starting Rust Web UI (WASM + /api proxy) on http://127.0.0.1:3001 (hidden) ..." -ForegroundColor Yellow
        Start-StudioProcess "web" "web --host 127.0.0.1 --port 3001 --dist `"$wasmDist`" --api-url http://127.0.0.1:8000"
    }

    if (-not $SkipMcp) {
        if (Test-PortListening 8200) {
            Write-Host "[OK] Rust MCP Server already running on http://127.0.0.1:8200" -ForegroundColor Green
        } else {
            Write-Host "[..] Starting Rust MCP Server on http://127.0.0.1:8200 (hidden) ..." -ForegroundColor Yellow
            Start-StudioProcess "mcp" "mcp --host 127.0.0.1 --port 8200"
        }
    }
}

# Wait for Backend health (up to 25s)
$apiReady = $false
for ($i = 0; $i -lt 50; $i++) {
    try {
        $null = Invoke-RestMethod -Uri "http://127.0.0.1:8000/api/health" -TimeoutSec 2 -ErrorAction Stop
        $apiReady = $true
        break
    } catch {
        Start-Sleep -Milliseconds 500
    }
}

# Wait for Web UI port (up to 25s)
$webReady = $false
for ($i = 0; $i -lt 50; $i++) {
    if (Test-PortListening 3001) {
        $webReady = $true
        break
    }
    Start-Sleep -Milliseconds 500
}

Write-Host ""
if ($apiReady) {
    Write-Host "[READY] Backend API : http://127.0.0.1:8000/api/health" -ForegroundColor Green
} else {
    Write-Host "[WARN]  Backend API is still booting on port 8000" -ForegroundColor Yellow
}
if ($webReady) {
    Write-Host "[READY] Web Studio  : http://127.0.0.1:3001/studio" -ForegroundColor Green
    Write-Host "[READY] Schedule/YT : http://127.0.0.1:3001/schedule" -ForegroundColor Green
} else {
    Write-Host "[WARN]  Web UI is still compiling on port 3001" -ForegroundColor Yellow
}
if (-not $SkipMcp) {
    Write-Host "[INFO]  MCP Server  : http://127.0.0.1:8200/" -ForegroundColor Cyan
}

if (-not $NoBrowser -and $webReady) {
    Start-Process "http://127.0.0.1:3001/schedule"
}
