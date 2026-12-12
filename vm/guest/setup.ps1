# One-time setup of the Windows test VM for ncmd. Run as Administrator (SETUP.cmd does that).
#  - OpenSSH server (key auth for the host), firewall rule
#  - local admin 'ncmd' + auto-logon, so the desktop session exists for UI tests after every boot/revert
#  - no sleep / display-off / screensaver / lock, Windows Update auto-install off
#  - C:\ncmd with ui.ps1 (runs a command inside the interactive desktop session)
$ErrorActionPreference = 'Stop'
$src = $PSScriptRoot
function Step($m) { Write-Host "`n==> $m" -ForegroundColor Cyan }

$me = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not ([Security.Principal.WindowsPrincipal]$me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run this elevated (right-click SETUP.cmd -> Run as administrator)."
}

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
Restart-Service sshd

Step "Local test account 'ncmd' with auto-logon"
# A dedicated local admin: auto-logon can't use a PIN / Microsoft-account sign-in, and tests
# should not run in the owner's personal session anyway.
$testUser = 'ncmd'
$testPass = 'ncmd-test-vm'
if (-not (Get-LocalUser $testUser -ErrorAction SilentlyContinue)) {
    New-LocalUser $testUser -Password (ConvertTo-SecureString $testPass -AsPlainText -Force) `
        -PasswordNeverExpires -AccountNeverExpires -Description 'ncmd automated tests' | Out-Null
}
Add-LocalGroupMember -SID 'S-1-5-32-544' -Member $testUser -ErrorAction SilentlyContinue
$wl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Set-ItemProperty $wl AutoAdminLogon '1'
Set-ItemProperty $wl DefaultUserName $testUser
Set-ItemProperty $wl DefaultDomainName $env:COMPUTERNAME
Set-ItemProperty $wl DefaultPassword $testPass
# "Require Windows Hello sign-in" blocks password auto-logon on Win11
$pl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\PasswordLess\Device'
New-Item -Force $pl | Out-Null
Set-ItemProperty $pl DevicePasswordLessBuildVersion 0 -Type DWord
# Skip first-sign-in privacy pages / animation for the new account
$oobe = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE'
New-Item -Force $oobe | Out-Null
Set-ItemProperty $oobe DisablePrivacyExperience 1 -Type DWord
Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' EnableFirstLogonAnimation 0 -Type DWord

Step "Power: never sleep, no display-off, no lock on wake, no screensaver"
powercfg /change standby-timeout-ac 0
powercfg /change monitor-timeout-ac 0
powercfg /change hibernate-timeout-ac 0
powercfg /setacvalueindex SCHEME_CURRENT SUB_NONE CONSOLELOCK 0
powercfg /setactive SCHEME_CURRENT
$ss = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Control Panel\Desktop'
New-Item -Force $ss | Out-Null
Set-ItemProperty $ss ScreenSaveActive '0'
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
attrib -r C:\ncmd\ui.ps1   # files copied off the CD are read-only
icacls C:\ncmd /grant "*S-1-5-11:(OI)(CI)M" | Out-Null   # Authenticated Users: modify
try { Add-MpPreference -ExclusionPath C:\ncmd } catch { Write-Warning "Defender exclusion not added: $_" }

$ip = (Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' }).IPAddress -join ', '
Write-Host "`nDone. Test user: $testUser   IP: $ip" -ForegroundColor Green
Write-Host "Reboot (or let Claude do it) to auto-logon as '$testUser'." -ForegroundColor Green
Read-Host "Press Enter to close"
