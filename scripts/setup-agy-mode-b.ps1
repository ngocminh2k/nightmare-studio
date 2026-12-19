<#
.SYNOPSIS
    One-time setup to register Nightmare Studio MCP (:8200) and non-nagging permissions in `agy`.
.DESCRIPTION
    Run ONCE on your local machine so `agy` / `agy acp` automatically connects to
    http://127.0.0.1:8200/mcp without asking for repetitive per-tool confirmations.
#>
param(
    [string]$McpUrl = "http://127.0.0.1:8200/mcp"
)

$ErrorActionPreference = "Stop"

$agy = Get-Command agy -ErrorAction SilentlyContinue
if (-not $agy) {
    Write-Error "agy CLI not found on PATH. Install Google Antigravity CLI first and run 'agy login'."
    exit 1
}

Write-Host "[1/2] Registering MCP server 'nightmare-studio' -> $McpUrl ..." -ForegroundColor Cyan
& agy mcp add nightmare-studio --url $McpUrl
if ($LASTEXITCODE -ne 0) {
    Write-Warning "agy mcp add returned $LASTEXITCODE (server may already exist). Checking list:"
}
& agy mcp list

Write-Host ""
Write-Host "[2/2] Recommended one-time permission allowlist for zero-nag Mode B runs:" -ForegroundColor Cyan
Write-Host '  In ~/.gemini/antigravity-cli/settings.json, add "mcp(nightmare-studio/*)" to your Allow list,'
Write-Host '  or launch your /studio session in "Trusted Studio" / "Full Auto" approval mode.'
Write-Host "Done." -ForegroundColor Green
