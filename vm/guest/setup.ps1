# One-time setup of the Windows test VM for ncmd. Run as Administrator (SETUP.cmd does that).
#  - OpenSSH server (key auth for the host), firewall rule
#  - auto-logon, so the desktop session exists for UI tests after every boot/revert
#  - no sleep / display-off / screensaver / lock, Windows Update auto-install off
#  - C:\ncmd with ui.ps1 (runs a command inside the interactive desktop session)
$ErrorActionPreference = 'Stop'
$src = $PSScriptRoot
function Step($m) { Write-Host "`n==> $m" -ForegroundColor Cyan }

$me = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not ([Security.Principal.WindowsPrincipal]$me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run this elevated (right-click SETUP.cmd -> Run as administrator)."
}
$user = $env:USERNAME

Step "Installing OpenSSH server"
if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) {
    $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "/i `"$src\OpenSSH-Win64.msi`" /qn /norestart"
    if ($p.ExitCode -ne 0) { throw "OpenSSH MSI failed with exit code $($p.ExitCode)" }
}
Set-Service sshd -StartupType Automatic
Start-Service sshd
if (-not (Get-NetFirewallRule -Name ncmd-sshd -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -Name ncmd-sshd -DisplayName "OpenSSH (ncmd tests)" -Direction Inbound `
        -Protocol TCP -LocalPort 22 -Action Allow -Profile Any | Out-Null
}

Step "Authorizing the host's SSH key"
$ak = "$env:ProgramData\ssh\administrators_authorized_keys"
Copy-Item "$src\authorized_keys" $ak -Force
icacls $ak /inheritance:r /grant "*S-1-5-32-544:F" /grant "*S-1-5-18:F" | Out-Null
New-Item -ItemType Directory -Force "$env:USERPROFILE\.ssh" | Out-Null
Copy-Item "$src\authorized_keys" "$env:USERPROFILE\.ssh\authorized_keys" -Force
Restart-Service sshd

Step "Auto-logon for '$user'"
$sec = Read-Host "Windows password for '$user' (stored in the VM registry for auto-logon; just Enter if none)" -AsSecureString
$pw = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec))
$wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty $wl AutoAdminLogon '1'
Set-ItemProperty $wl DefaultUserName $user
Set-ItemProperty $wl DefaultDomainName $env:COMPUTERNAME
Set-ItemProperty $wl DefaultPassword $pw
# "Require Windows Hello sign-in" blocks password auto-logon on Win11
$pl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\PasswordLess\Device'
New-Item -Force $pl | Out-Null
Set-ItemProperty $pl DevicePasswordLessBuildVersion 0 -Type DWord

Step "Power: never sleep, no display-off, no lock on wake, no screensaver"
powercfg /change standby-timeout-ac 0
powercfg /change monitor-timeout-ac 0
powercfg /change hibernate-timeout-ac 0
powercfg /setacvalueindex SCHEME_CURRENT SUB_NONE CONSOLELOCK 0
powercfg /setactive SCHEME_CURRENT
Set-ItemProperty 'HKCU:\Control Panel\Desktop' ScreenSaveActive '0'
$pers = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization'
New-Item -Force $pers | Out-Null
Set-ItemProperty $pers NoLockScreen 1 -Type DWord

Step "Windows Update: no automatic install/reboot"
$au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
New-Item -Force $au | Out-Null
Set-ItemProperty $au NoAutoUpdate 1 -Type DWord
Set-ItemProperty $au NoAutoRebootWithLoggedOnUsers 1 -Type DWord

Step "C:\ncmd"
New-Item -ItemType Directory -Force C:\ncmd, C:\ncmd\run | Out-Null
Copy-Item "$src\ui.ps1" C:\ncmd\ui.ps1 -Force
try { Add-MpPreference -ExclusionPath C:\ncmd } catch { Write-Warning "Defender exclusion not added: $_" }

$ip = (Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' }).IPAddress -join ', '
Write-Host "`nDone. User: $user   IP: $ip" -ForegroundColor Green
Write-Host "Tell Claude the username above; it will take it from here." -ForegroundColor Green
Read-Host "Press Enter to close"
