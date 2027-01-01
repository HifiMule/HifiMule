# smoke-windows.ps1 — Windows installer smoke test for HifiMule
# Runs from the directory containing one installer: the .msi or the *-setup.exe.
#
# Steps:
#   1. Silent install
#   2. Launch installed application
#   3. Poll daemon health endpoint (30s timeout)
#   4. Silent uninstall
#
# With HIFIMULE_SMOKE_UPGRADE_FROM=<folder with the older installer>, that version
# is installed and used first, and the new one is then installed over it.
#
# Exit code 0 = PASS, non-zero = FAIL with diagnostic output.

$ErrorActionPreference = "Stop"

function Write-Step([string]$msg) {
    Write-Host ""
    Write-Host "==> $msg"
}

function Fail([string]$platform, [string]$step, [string]$message) {
    Write-Host "FAIL [platform=$platform] [step=$step]: $message"
    exit 1
}

$Platform = "windows"

function Get-InstallDir {
    $registryPaths = @(
        "HKLM:\SOFTWARE\HifiMule",
        "HKLM:\SOFTWARE\WOW6432Node\HifiMule",
        "HKCU:\SOFTWARE\HifiMule"
    )
    foreach ($path in $registryPaths) {
        $value = Get-ItemProperty -Path $path -Name "InstallDir" -ErrorAction SilentlyContinue
        if ($value -and $value.InstallDir -and (Test-Path $value.InstallDir)) {
            return $value.InstallDir
        }
    }

    $fallbacks = @(
        "C:\Program Files\HifiMule",
        "C:\Program Files (x86)\HifiMule"
    )
    foreach ($path in $fallbacks) {
        if (Test-Path $path) {
            return $path
        }
    }
    return $null
}

function Assert-UiReady([string]$marker) {
    $runtime = Join-Path $env:APPDATA "HifiMule\runtime"
    if ($env:HIFIMULE_APP_DATA_DIR) { $runtime = Join-Path $env:HIFIMULE_APP_DATA_DIR "runtime" }
    $readyPath = Join-Path $runtime "ui-ready-$marker.json"
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $ready = Get-Content $readyPath -Raw | ConvertFrom-Json
            $owner = Get-Content (Join-Path $runtime "owner.json") -Raw | ConvertFrom-Json
            if ($ready.smokeId -eq $marker -and $ready.state -eq "hydrated" -and
                $ready.daemonPid -eq $owner.pid -and $ready.instanceId -eq $owner.instanceId -and
                (Get-Process -Id $ready.uiPid -ErrorAction SilentlyContinue)) {
                Write-Host "UI_ATTACHMENT_EVIDENCE $($ready | ConvertTo-Json -Compress)"
                Remove-Item $readyPath
                return
            }
        } catch { }
        Start-Sleep -Milliseconds 250
    }
    Fail $Platform "ui-hydration" "Installed UI did not confirm current-state hydration"
}

function Get-Installer([string]$folder) {
    $found = @(Get-ChildItem -Path $folder -File | Where-Object { $_.Extension -eq ".msi" -or $_.Name -like "*-setup.exe" })
    if ($found.Count -ne 1) { Fail $Platform "install" "Expected one installer in $folder, found $($found.Count)" }
    return $found[0]
}

function Install-Package([System.IO.FileInfo]$installer) {
    if ($installer.Extension -eq ".msi") {
        $installLog = Join-Path (Get-Location) 'hifimule-msi-install.log'
        $proc = Start-Process msiexec.exe `
            -ArgumentList "/i `"$($installer.FullName)`" /qn /norestart /L*v `"$installLog`"" `
            -Wait -PassThru -NoNewWindow
        if ($proc.ExitCode -ne 0) { Fail $Platform "install" "msiexec returned exit code $($proc.ExitCode)" }
        if (Select-String -LiteralPath $installLog -Pattern 'Warning 1946' -Quiet) {
            Fail $Platform "install-shortcut" "MSI could not set a shortcut property; inspect $installLog"
        }
        return
    }
    $proc = Start-Process $installer.FullName -ArgumentList "/S" -Wait -PassThru
    if ($proc.ExitCode -ne 0) { Fail $Platform "install" "The setup program returned exit code $($proc.ExitCode)" }
}

function Uninstall-Package([System.IO.FileInfo]$installer) {
    if ($installer.Extension -eq ".msi") {
        $proc = Start-Process msiexec.exe -ArgumentList "/x `"$($installer.FullName)`" /qn /norestart" -Wait -PassThru -NoNewWindow
    } else {
        $folder = (Get-InstallDir).TrimEnd('\')
        # Without _?= the uninstaller continues from a copy and returns at once.
        $proc = Start-Process (Join-Path $folder "uninstall.exe") -ArgumentList "/S _?=$folder" -Wait -PassThru
    }
    if ($proc.ExitCode -ne 0) { Fail $Platform "uninstall" "The uninstaller returned exit code $($proc.ExitCode)" }
}

# What the user sees in "Installed apps".
function Get-InstalledVersions {
    $keys = @(
        "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*",
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*",
        "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*"
    )
    return @(Get-ItemProperty -Path $keys -ErrorAction SilentlyContinue |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq "HifiMule" } |
        ForEach-Object { $_.DisplayVersion })
}

function Assert-OneInstall([string]$installerName) {
    $expected = [regex]::Match($installerName, '\d+\.\d+\.\d+').Value
    $versions = @(Get-InstalledVersions)
    if ($versions.Count -ne 1 -or $versions[0] -ne $expected) {
        Fail $Platform "install" "Expected only version $expected installed, found '$($versions -join ', ')'"
    }
}

function Find-Interface {
    $installDir = Get-InstallDir
    if (-not $installDir) {
        Fail $Platform "launch" "Install directory not found in registry or common install locations"
    }
    $exe = Get-ChildItem $installDir -Filter "hifimule-ui.exe" -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $exe) { Fail $Platform "launch" "hifimule-ui.exe not found under $installDir" }
    return $exe
}

$descriptorPath = Join-Path $env:APPDATA "HifiMule\runtime\owner.json"
if ($env:HIFIMULE_APP_DATA_DIR) { $descriptorPath = Join-Path $env:HIFIMULE_APP_DATA_DIR "runtime\owner.json" }

function Invoke-Daemon([string]$method, $params) {
    $descriptor = Get-Content $descriptorPath -Raw | ConvertFrom-Json
    if ($descriptor.schemaVersion -ne 1 -or $descriptor.protocolVersion -ne 1) { throw "incompatible descriptor" }
    $request = @{ jsonrpc = "2.0"; method = $method; params = $params; id = 1 } | ConvertTo-Json -Depth 6 -Compress
    $answer = Invoke-RestMethod -Uri "http://127.0.0.1:$($descriptor.port)" -Method Post -Body $request `
        -ContentType "application/json" -Headers @{ Authorization = "Bearer $($descriptor.token)" } -TimeoutSec 5
    if ($answer.PSObject.Properties['error'] -and $answer.error) { throw "$method failed: $($answer.error.message)" }
    return $answer.result
}

# The version to upgrade, used as its owner would: started, set up, closed. Its
# daemon stays, as it does when only the window was closed; the installer of the
# new version has to stop it.
function Install-Baseline([string]$folder) {
    $old = Get-Installer $folder
    Write-Host "  Upgrading from: $($old.Name)"
    Install-Package $old
    $script:oldProgram = (Get-FileHash (Find-Interface).FullName).Hash
    $smokeId = [guid]::NewGuid().ToString()
    $ui = Start-Process (Find-Interface).FullName -ArgumentList "--smoke-id $smokeId" -WindowStyle Hidden -PassThru
    Assert-UiReady $smokeId
    $userProfile = @{ id = "smoke-upgrade"; name = "Kept by upgrades"; description = "Smoke test"; deviceProfile = $null }
    try { Invoke-Daemon "device_profiles.create" @{ profile = $userProfile } | Out-Null }
    catch { Fail $Platform "upgrade" "Could not create user data with the older version: $($_.Exception.Message)" }
    Stop-Process -Id $ui.Id -Force
    return [int](Get-Content $descriptorPath -Raw | ConvertFrom-Json).pid
}

# --- STEP 1: Install ---
Write-Step "STEP 1: Installing ..."
$installer = Get-Installer (Get-Location)
Write-Host "  Installer: $($installer.Name)"
Write-Host "  SHA256: $((Get-FileHash $installer.FullName -Algorithm SHA256).Hash)"
if ($env:HIFIMULE_SMOKE_UPGRADE_FROM) {
    $oldDaemon = Install-Baseline $env:HIFIMULE_SMOKE_UPGRADE_FROM
}
Install-Package $installer
Assert-OneInstall $installer.Name
# Both packages may have the same version.
if ($env:HIFIMULE_SMOKE_UPGRADE_FROM -and (Get-FileHash (Find-Interface).FullName).Hash -eq $oldProgram) {
    Fail $Platform "upgrade" "The installed interface is still the older one"
}
if ($env:HIFIMULE_SMOKE_UPGRADE_FROM -and (Get-Process -Id $oldDaemon -ErrorAction SilentlyContinue)) {
    Fail $Platform "upgrade" "The older daemon still runs after the upgrade"
}
Write-Host "  Install OK"

# --- STEP 2: Launch ---
Write-Step "STEP 2: Launching HifiMule ..."
$exe = Find-Interface
Write-Host "  Executable: $($exe.FullName)"
$smokeId = [guid]::NewGuid().ToString()
$appProc = Start-Process $exe.FullName -ArgumentList "--smoke-id $smokeId" -WindowStyle Hidden -PassThru

# --- STEP 3: Daemon health poll ---
Write-Step "STEP 3: Polling daemon health (30s timeout) ..."
$body = '{"jsonrpc":"2.0","method":"daemon.health","params":{},"id":1}'
$ok = $false
for ($i = 0; $i -lt 30; $i++) {
    try {
        $descriptor = Get-Content $descriptorPath -Raw | ConvertFrom-Json
        if ($descriptor.schemaVersion -ne 1 -or $descriptor.protocolVersion -ne 1) { throw "incompatible descriptor" }
        $headers = @{ Authorization = "Bearer $($descriptor.token)" }
        $r = Invoke-RestMethod `
            -Uri "http://127.0.0.1:$($descriptor.port)" `
            -Method Post `
            -Body $body `
            -ContentType "application/json" `
            -Headers $headers `
            -TimeoutSec 2 `
            -ErrorAction SilentlyContinue
        if ($r.result.data.status -eq "ok" -and $r.result.data.instanceId -eq $descriptor.instanceId) {
            $ok = $true
            break
        }
    } catch {
        # Daemon not ready yet — keep polling
    }
    Start-Sleep 1
}
if (-not $ok) {
    if (Test-Path $descriptorPath) {
        $safe = Get-Content $descriptorPath -Raw | ConvertFrom-Json | Select-Object schemaVersion, protocolVersion, instanceId, pid, port, launchGeneration
        Write-Host "DIAGNOSTIC: $($safe | ConvertTo-Json -Compress)"
    } else {
        Write-Host "DIAGNOSTIC: owner descriptor was not published"
    }
    Fail $Platform "daemon-health" "Daemon did not respond with status=ok after 30s"
}
Assert-UiReady $smokeId
Write-Host "  Daemon responded OK"
$safe = Get-Content $descriptorPath -Raw | ConvertFrom-Json | Select-Object schemaVersion, protocolVersion, instanceId, pid, port, launchGeneration
Write-Host "  LIFECYCLE_EVIDENCE os=Windows architecture=$env:PROCESSOR_ARCHITECTURE descriptor=$($safe | ConvertTo-Json -Compress)"

try {
    Invoke-WebRequest -Uri "http://127.0.0.1:$($descriptor.port)" -Method Post -Body $body `
        -ContentType "application/json" -TimeoutSec 2 -ErrorAction Stop | Out-Null
    Fail $Platform "local-access" "Unauthenticated health request was accepted"
} catch {
    if ($_.Exception.Response.StatusCode.value__ -ne 401) {
        Fail $Platform "local-access" "Unauthenticated health request did not return 401"
    }
}

Write-Step "STEP 3a: Concurrent launch and UI close/reopen ..."
$initialPid = [int]$descriptor.pid
$initialInstance = [string]$descriptor.instanceId
$secondSmokeId = [guid]::NewGuid().ToString()
$secondUi = Start-Process $exe.FullName -ArgumentList "--smoke-id $secondSmokeId" -WindowStyle Hidden -PassThru
for ($i = 0; $i -lt 40; $i++) {
    $secondUi.Refresh()
    if ($secondUi.HasExited) { break }
    Start-Sleep -Milliseconds 250
}
$secondUi.Refresh()
if (-not $secondUi.HasExited -or $secondUi.ExitCode -ne 0) {
    Fail $Platform "concurrent-launch" "Second UI did not exit cleanly within 10s"
}
$appProc.Refresh()
if ($appProc.HasExited) {
    Fail $Platform "concurrent-launch" "Original UI did not survive"
}
Write-Host "UI_PROCESS_EVIDENCE stage=concurrent-launch survivingPid=$($appProc.Id) loserPid=$($secondUi.Id) loserExitCode=$($secondUi.ExitCode)"
$afterConcurrent = Get-Content $descriptorPath -Raw | ConvertFrom-Json
if ($afterConcurrent.pid -ne $initialPid -or $afterConcurrent.instanceId -ne $initialInstance) {
    Fail $Platform "concurrent-launch" "Daemon identity changed"
}
if ($appProc -and -not $appProc.HasExited) { Stop-Process -Id $appProc.Id -Force }
Start-Sleep 1
if (-not (Get-Process -Id $initialPid -ErrorAction SilentlyContinue)) {
    Fail $Platform "close-ui" "Closing the UI stopped the daemon"
}
$smokeId = [guid]::NewGuid().ToString()
$appProc = Start-Process $exe.FullName -ArgumentList "--smoke-id $smokeId" -WindowStyle Hidden -PassThru
Start-Sleep 2
Assert-UiReady $smokeId
$afterReopen = Get-Content $descriptorPath -Raw | ConvertFrom-Json
if ($afterReopen.pid -ne $initialPid -or $afterReopen.instanceId -ne $initialInstance) {
    Fail $Platform "reopen-ui" "Reopen created a competing daemon"
}
Write-Host "  Concurrent launch and close/reopen preserved PID and instance"

Write-Step "STEP 3b: Daemon crash recovery ..."
Stop-Process -Id $initialPid -Force
for ($i = 0; $i -lt 10; $i++) {
    if (-not (Get-Process -Id $initialPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 500
}
if (Get-Process -Id $initialPid -ErrorAction SilentlyContinue) {
    Fail $Platform "crash-recovery" "Unable to terminate the original daemon"
}
if ($appProc -and -not $appProc.HasExited) {
    Stop-Process -Id $appProc.Id -Force
}
$smokeId = [guid]::NewGuid().ToString()
$appProc = Start-Process $exe.FullName -ArgumentList "--smoke-id $smokeId" -WindowStyle Hidden -PassThru
$recovered = $null
for ($i = 0; $i -lt 30; $i++) {
    try {
        $candidate = Get-Content $descriptorPath -Raw | ConvertFrom-Json
        if ($candidate.instanceId -eq $initialInstance -or $candidate.pid -eq $initialPid) {
            throw "stale descriptor"
        }
        $headers = @{ Authorization = "Bearer $($candidate.token)" }
        $r = Invoke-RestMethod -Uri "http://127.0.0.1:$($candidate.port)" -Method Post `
            -Body $body -ContentType "application/json" -Headers $headers -TimeoutSec 2
        if ($r.result.data.status -eq "ok" -and $r.result.data.instanceId -eq $candidate.instanceId) {
            $recovered = $candidate
            break
        }
    } catch {
        # The new daemon has not replaced the stale descriptor yet.
    }
    Start-Sleep 1
}
if (-not $recovered) {
    Fail $Platform "crash-recovery" "UI did not recover a fresh authenticated daemon within 30s"
}
Assert-UiReady $smokeId
$safeRecovered = $recovered | Select-Object schemaVersion, protocolVersion, instanceId, pid, port, launchGeneration
Write-Host "  RECOVERY_EVIDENCE os=Windows architecture=$env:PROCESSOR_ARCHITECTURE descriptor=$($safeRecovered | ConvertTo-Json -Compress)"
$initialPid = [int]$recovered.pid
if ($env:HIFIMULE_SMOKE_UPGRADE_FROM) {
    # The daemon chooses the identifier of a new profile.
    try { $profiles = Invoke-Daemon "device_profiles.list" @{} | ConvertTo-Json -Depth 20 } catch { $profiles = $_.Exception.Message }
    if ($profiles -notlike '*"Kept by upgrades"*') { Fail $Platform "upgrade" "User data of the older version was lost" }
    Write-Host "  User data of the older version was kept"
}

# --- STEP 4: Uninstall ---
Write-Step "STEP 4: Uninstalling ..."
if ($appProc -and -not $appProc.HasExited) {
    Stop-Process -Id $appProc.Id -Force -ErrorAction SilentlyContinue
    Start-Sleep 2
}
Uninstall-Package $installer
if (Get-Process -Id $initialPid -ErrorAction SilentlyContinue) {
    Fail $Platform "uninstall" "Daemon PID $initialPid remains after uninstall"
}
if (@(Get-InstalledVersions).Count -ne 0) { Fail $Platform "uninstall" "HifiMule is still listed as installed" }
Write-Host "  Uninstall OK"

Write-Host ""
Write-Host "DEVICE_SHUTDOWN_EVIDENCE os=Windows architecture=$env:PROCESSOR_ARCHITECTURE status=UNVERIFIED transport=UNVERIFIED artifact=installed shutdownId=UNVERIFIED elapsedMs=UNVERIFIED outcome=UNVERIFIED integrity=UNVERIFIED ownershipCleanup=UNVERIFIED reason=no-real-device-or-human-tray-session"
Write-Host "PASS: Windows smoke test complete (real-device active Quit remains UNVERIFIED)"
