# Start Nightmare Studio MCP service (Rust default, -LegacyPython fallback)
# Primary LLM + Image + Video gateway: muse2api (http://127.0.0.1:18610)
# TTS service: VoiceStudio / OmniVoice (http://127.0.0.1:3900)
param(
    [switch]$LegacyPython
)

$studioRoot = Split-Path -Parent $PSScriptRoot
$rustBin = Join-Path $studioRoot "target\release\nightmare-studio.exe"

if ($LegacyPython) {
    Start-Process powershell -ArgumentList @("-NoExit", "-Command", "cd '$studioRoot'; python -m uvicorn app.mcp_server:app --host 127.0.0.1 --port 8200") -WindowStyle Minimized
} else {
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
    if (Test-Path $cargoBin) {
        $env:PATH = "$cargoBin;$env:PATH"
    }
    if (-not (Test-Path $rustBin)) {
        Push-Location $studioRoot
        cargo build --release --bin nightmare-studio
        if ($LASTEXITCODE -ne 0) { Pop-Location; throw "Rust release build failed" }
        Pop-Location
    }
    Start-Process powershell -ArgumentList @("-NoExit", "-Command", "Set-Location '$studioRoot'; & '$rustBin' mcp --host 127.0.0.1 --port 8200") -WindowStyle Minimized
}

Write-Host "Services starting..."
Write-Host "  MCP server: http://127.0.0.1:8200/"
Write-Host "  muse2api:   http://127.0.0.1:18610/ (LLM + Image + Video)"
Write-Host "  VoiceStudio: http://127.0.0.1:3900/ (TTS)"
