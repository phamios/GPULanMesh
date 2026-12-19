<#
.SYNOPSIS
  Install LanMesh on a Windows machine (coordinator or worker).

.EXAMPLE
  # Coordinator (the Xeon server that holds the GGUF file):
  powershell -ExecutionPolicy Bypass -File install-windows.ps1 -Coordinator -Secret "same-secret-everywhere"

  # Worker (any other PC on the LAN):
  powershell -ExecutionPolicy Bypass -File install-windows.ps1 -Secret "same-secret-everywhere"

.NOTES
  * Every machine MUST run the same llama.cpp build (RPC protocol is versioned):
    pass the same -LlamaTag (e.g. b7500) everywhere, or use -LlamaZip with the same zip.
  * Run from an elevated PowerShell (firewall rules + startup task).
#>
param(
    [ValidateSet("auto", "cpu", "cuda", "vulkan")]
    [string]$Backend = "auto",
    [string]$InstallDir = "$env:ProgramData\LanMesh",
    [string]$Secret = "",
    [switch]$Coordinator,
    [string]$LlamaTag = "latest",
    [string]$LlamaZip = "",
    [switch]$NoService
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

function Assert-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not (New-Object Security.Principal.WindowsPrincipal($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Run this script from an elevated (Administrator) PowerShell."
    }
}
Assert-Admin

New-Item -ItemType Directory -Force -Path $InstallDir, "$InstallDir\llama", "$InstallDir\models" | Out-Null

# 1. lanmesh.exe ---------------------------------------------------------------
$exe = @("$PSScriptRoot\lanmesh.exe", "$PSScriptRoot\..\target\release\lanmesh.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $exe) { throw "lanmesh.exe not found next to this script (build with: cargo build --release)." }
Copy-Item $exe "$InstallDir\lanmesh.exe" -Force
Write-Host "✓ lanmesh.exe -> $InstallDir"

# 2. Backend detection ----------------------------------------------------------
if ($Backend -eq "auto") {
    if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) { $Backend = "cuda" }
    elseif (Get-CimInstance Win32_VideoController | Where-Object { $_.Name -match "Radeon|AMD|Arc" }) { $Backend = "vulkan" }
    else { $Backend = "cpu" }
}
Write-Host "✓ llama.cpp backend: $Backend"

# 3. llama.cpp binaries ---------------------------------------------------------
if (-not (Test-Path "$InstallDir\llama\llama-server.exe")) {
    $tmp = Join-Path $env:TEMP "lanmesh-llama"
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    $zips = @()
    if ($LlamaZip) {
        $zips += $LlamaZip
    } else {
        $hdr = @{ "User-Agent" = "lanmesh-installer" }
        $pattern = switch ($Backend) {
            "cuda"   { "^llama-.*-bin-win-cuda-12.*-x64\.zip$" }   # CUDA 12 still supports Pascal GPUs
            "vulkan" { "^llama-.*-bin-win-vulkan-x64\.zip$" }
            default  { "^llama-.*-bin-win-cpu-x64\.zip$" }
        }
        if ($LlamaTag -eq "latest") {
            # "latest" may point at a tag without binaries: take the newest build that has our asset.
            $rels = Invoke-RestMethod -Uri "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=30" -Headers $hdr
            $rel = $rels | Where-Object { $_.assets | Where-Object { $_.name -match $pattern } } | Select-Object -First 1
            if (-not $rel) { throw "No recent llama.cpp release has an asset matching $pattern" }
        } else {
            $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/$LlamaTag" -Headers $hdr
        }
        $asset = $rel.assets | Where-Object { $_.name -match $pattern } | Select-Object -First 1
        if (-not $asset) { throw "No llama.cpp asset matching $pattern in release $($rel.tag_name)" }
        $wanted = @($asset)
        if ($Backend -eq "cuda") {
            $cudart = $rel.assets | Where-Object { $_.name -match "^cudart-llama-bin-win-cuda-12.*-x64\.zip$" } | Select-Object -First 1
            if ($cudart) { $wanted += $cudart }
        }
        foreach ($a in $wanted) {
            $dst = Join-Path $tmp $a.name
            Write-Host "  downloading $($a.name) ($($rel.tag_name))"
            Invoke-WebRequest -Uri $a.browser_download_url -OutFile $dst
            $zips += $dst
        }
        Set-Content "$InstallDir\llama\VERSION.txt" $rel.tag_name
    }
    foreach ($z in $zips) { Expand-Archive -Path $z -DestinationPath "$tmp\x" -Force }
    # Flatten: copy every file from wherever the zip put it.
    Get-ChildItem "$tmp\x" -Recurse -File | ForEach-Object { Copy-Item $_.FullName "$InstallDir\llama\" -Force }
}
foreach ($b in "llama-server.exe", "rpc-server.exe") {
    # Newer llama.cpp builds ship rpc-server as ggml-rpc-server.exe (LanMesh accepts both).
    if (-not (Test-Path "$InstallDir\llama\$b") -and -not (Test-Path "$InstallDir\llama\ggml-$b")) {
        Write-Warning "$b missing. Build llama.cpp with: cmake -B build -DGGML_RPC=ON [-DGGML_CUDA=ON|-DGGML_VULKAN=ON]; cmake --build build --config Release"
    }
}
Write-Host "✓ llama.cpp in $InstallDir\llama ($(Get-Content "$InstallDir\llama\VERSION.txt" -ErrorAction SilentlyContinue))"

# 4. Config -------------------------------------------------------------------
$cfg = "$InstallDir\lanmesh.toml"
if (-not (Test-Path $cfg)) {
    $initArgs = @("init", "-c", $cfg)
    if ($Coordinator) { $initArgs += "--coordinator" }
    & "$InstallDir\lanmesh.exe" @initArgs | Out-Null
    if ($Secret) {
        (Get-Content $cfg) -replace '^secret = ".*?"', "secret = `"$Secret`"" | Set-Content $cfg -Encoding UTF8
    }
    Write-Host "✓ config: $cfg"
} else {
    Write-Host "• keeping existing config: $cfg"
}

# 5. Firewall (LAN only) -----------------------------------------------------------
$rules = @(
    @{ Name = "LanMesh discovery"; Proto = "UDP"; Port = "47800" },
    @{ Name = "LanMesh gateway";   Proto = "TCP"; Port = "47811" },
    @{ Name = "LanMesh rpc";       Proto = "TCP"; Port = "50052-50060" }
)
foreach ($r in $rules) {
    Get-NetFirewallRule -DisplayName $r.Name -ErrorAction SilentlyContinue | Remove-NetFirewallRule
    New-NetFirewallRule -DisplayName $r.Name -Direction Inbound -Action Allow -Protocol $r.Proto `
        -LocalPort $r.Port -RemoteAddress LocalSubnet -Profile Private, Domain | Out-Null
}
Write-Host "✓ firewall: UDP 47800, TCP 47811, TCP 50052-50060 (LocalSubnet, Private/Domain profiles)"
$netCat = (Get-NetConnectionProfile | Select-Object -First 1).NetworkCategory
if ($netCat -eq "Public") {
    Write-Warning "This network is marked PUBLIC: rules above do not apply. Set it to Private: Set-NetConnectionProfile -NetworkCategory Private"
}

# 6. Autostart ------------------------------------------------------------------
if (-not $NoService) {
    $task = "LanMesh"
    Unregister-ScheduledTask -TaskName $task -Confirm:$false -ErrorAction SilentlyContinue
    $action = New-ScheduledTaskAction -Execute "$InstallDir\lanmesh.exe" -Argument "run -c `"$cfg`"" -WorkingDirectory $InstallDir
    $trigger = New-ScheduledTaskTrigger -AtStartup
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $principal = New-ScheduledTaskPrincipal -UserId "SYSTEM" -LogonType ServiceAccount -RunLevel Highest
    Register-ScheduledTask -TaskName $task -Action $action -Trigger $trigger -Settings $settings -Principal $principal | Out-Null
    Start-ScheduledTask -TaskName $task
    Write-Host "✓ startup task '$task' registered and started"
}

$ip = (Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notmatch "^(127|169\.254)" } | Select-Object -First 1).IPAddress
Write-Host ""
Write-Host "Dashboard:  http://${ip}:47811"
Write-Host "Secret:     $((Select-String -Path $cfg -Pattern '^secret').Line)"
if ($Coordinator) {
    Write-Host "Next: put the GGUF in $InstallDir\models and set [[models]].path in $cfg, then restart the task."
}
