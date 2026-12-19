# Double-click launcher logic for Windows packages (called by the .bat files).
param([ValidateSet("worker", "server", "uninstall")][string]$Role = "worker")
$ErrorActionPreference = "Stop"

# Files extracted from a downloaded zip carry "Mark of the Web": clear it.
Get-ChildItem -LiteralPath $PSScriptRoot -Recurse | Unblock-File -ErrorAction SilentlyContinue

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not (New-Object Security.Principal.WindowsPrincipal($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Start-Process powershell -Verb RunAs -ArgumentList @(
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"", "-Role", $Role)
    exit
}

if ($Role -eq "uninstall") {
    Unregister-ScheduledTask -TaskName LanMesh -Confirm:$false -ErrorAction SilentlyContinue
    Get-Process lanmesh, llama-server, rpc-server, ggml-rpc-server -ErrorAction SilentlyContinue | Stop-Process -Force
    Get-NetFirewallRule -DisplayName "LanMesh*" -ErrorAction SilentlyContinue | Remove-NetFirewallRule
    Remove-Item -LiteralPath "$env:PUBLIC\Desktop\LanMesh Dashboard.url", "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\LanMesh Dashboard.url" -ErrorAction SilentlyContinue
    Write-Host "Da go LanMesh. Thu muc C:\ProgramData\LanMesh duoc giu lai (xoa tay neu muon)." -ForegroundColor Green
    Read-Host "Nhan Enter de dong"
    exit
}

try {
    $secret = (Get-Content -LiteralPath "$PSScriptRoot\cluster-secret.txt" -Raw).Trim()
    $opts = @{ Secret = $secret }
    # Pinned llama.cpp build: every machine must run the same one (RPC protocol is versioned).
    $tagFile = Join-Path $PSScriptRoot "llama-tag.txt"
    if (Test-Path -LiteralPath $tagFile) { $opts.LlamaTag = (Get-Content -LiteralPath $tagFile -Raw).Trim() }
    if ($Role -eq "server") { $opts.Coordinator = $true }
    & "$PSScriptRoot\install-windows.ps1" @opts

    # Start Menu + Desktop shortcuts to the dashboard.
    $url = "[InternetShortcut]`r`nURL=http://localhost:47811`r`n"
    Set-Content -LiteralPath "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\LanMesh Dashboard.url" -Value $url
    Set-Content -LiteralPath "$env:PUBLIC\Desktop\LanMesh Dashboard.url" -Value $url

    Start-Sleep -Seconds 3
    Start-Process "http://localhost:47811"
    Write-Host ""
    Write-Host "LanMesh da duoc cai dat. Dashboard: http://localhost:47811" -ForegroundColor Green
} catch {
    Write-Host "LOI: $_" -ForegroundColor Red
}
Read-Host "Nhan Enter de dong"
