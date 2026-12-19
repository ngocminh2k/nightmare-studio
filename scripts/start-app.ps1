<#
.SYNOPSIS
    Start the full Nightmare Studio application stack in one command:
      1. Backend FastAPI server (http://127.0.0.1:8000)
      2. Web Dashboard Next.js  (http://127.0.0.1:3001)
      3. MCP Server             (http://127.0.0.1:8200)

.EXAMPLE
    .\scripts\start-app.ps1
    .\scripts\start-app.ps1 -NoBrowser
#>
param(
    [switch]$NoBrowser,
    [switch]$SkipMcp
)

$ErrorActionPreference = "Stop"
$studioRoot = Split-Path -Parent $PSScriptRoot
$webRoot = Join-Path $studioRoot "web"
$logDir = Join-Path $studioRoot "logs"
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

Write-Host "=== Starting Nightmare Studio App ===" -ForegroundColor Cyan

# 1. FastAPI Backend (port 8000)
if (Test-PortListening 8000) {
    Write-Host "[OK] Backend API already running on http://127.0.0.1:8000" -ForegroundColor Green
} else {
    Write-Host "[..] Starting FastAPI Backend on http://127.0.0.1:8000 ..." -ForegroundColor Yellow
    $apiCmd = "Set-Location '$studioRoot'; `$env:NIGHTMARE_TTS_MODE='story'; `$env:NIGHTMARE_WATCHDOG_ENABLED='1'; python -m uvicorn app.main:app --host 127.0.0.1 --port 8000"
    Start-Process powershell -ArgumentList @("-NoExit", "-Command", $apiCmd) -WindowStyle Minimized
}

# 2. Next.js Web UI (port 3001)
if (Test-PortListening 3001) {
    Write-Host "[OK] Web UI already running on http://127.0.0.1:3001" -ForegroundColor Green
} else {
    Write-Host "[..] Starting Next.js Web UI on http://127.0.0.1:3001 ..." -ForegroundColor Yellow
    $webCmd = "Set-Location '$webRoot'; `$env:NIGHTMARE_API_BASE_URL='http://127.0.0.1:8000'; npm run dev"
    Start-Process powershell -ArgumentList @("-NoExit", "-Command", $webCmd) -WindowStyle Minimized
}

# 3. MCP Server (port 8200)
if (-not $SkipMcp) {
    if (Test-PortListening 8200) {
        Write-Host "[OK] MCP Server already running on http://127.0.0.1:8200" -ForegroundColor Green
    } else {
        Write-Host "[..] Starting MCP Server on http://127.0.0.1:8200 ..." -ForegroundColor Yellow
        $mcpCmd = "Set-Location '$studioRoot'; python -m uvicorn app.mcp_server:app --host 127.0.0.1 --port 8200"
        Start-Process powershell -ArgumentList @("-NoExit", "-Command", $mcpCmd) -WindowStyle Minimized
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
