# Run a command line inside the logged-in desktop session and relay its stdout/stderr/exit code.
# SSH sessions have no desktop, so window/input/clipboard/screenshot tests must go through this.
#   powershell -File C:\ncmd\ui.ps1 -B64 <base64 of UTF-8 command line> [-Elevated] [-Timeout 60]
# Runs as a one-shot scheduled task (LogonType Interactive), ~2-3 s round trip. Default is normal
# (medium) integrity, so UIPI behaves like a double-clicked program; -Elevated = run as admin.
# (PsExec -i was tried: ~25 s per call because it installs its service and authenticates each time.)
# The job runs under `conhost --headless`: no console window, so the window under test keeps focus.
param([string]$B64, [string]$Command, [switch]$Elevated, [int]$Timeout = 60)
$ErrorActionPreference = 'Stop'
if ($B64) { $Command = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($B64)) }
if (-not $Command) { throw "no command given" }

$user = (Get-CimInstance Win32_ComputerSystem).UserName
if (-not $user) { [Console]::Error.WriteLine("ui.ps1: nobody is logged in at the console"); exit 125 }

$id = [guid]::NewGuid().ToString('N').Substring(0, 8)
$dir = "C:\ncmd\run\$id"
New-Item -ItemType Directory -Force $dir | Out-Null
# NB: `>file echo %ERRORLEVEL%` — the usual `echo %ERRORLEVEL%>file` breaks for 0-9 (parsed as handle redirect)
$job = "@echo off`r`nchcp 65001 >nul`r`ncd /d C:\ncmd`r`n$Command > `"$dir\out.txt`" 2> `"$dir\err.txt`"`r`n" +
       ">`"$dir\code.tmp`" echo %ERRORLEVEL%`r`nmove /y `"$dir\code.tmp`" `"$dir\code.txt`" >nul`r`n"
[IO.File]::WriteAllText("$dir\job.cmd", $job, (New-Object Text.UTF8Encoding $false))
$conhost = "$env:SystemRoot\System32\conhost.exe"
$jobArgs = "--headless `"$env:SystemRoot\System32\cmd.exe`" /c `"$dir\job.cmd`""

$name = $null
try {
    $action = New-ScheduledTaskAction -Execute $conhost -Argument $jobArgs
    $level = if ($Elevated) { 'Highest' } else { 'Limited' }
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel $level
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit (New-TimeSpan -Minutes 30) -MultipleInstances Parallel
    $name = "ncmd-ui-$id"
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
    Start-ScheduledTask -TaskName $name
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path "$dir\code.txt")) {
        if ($sw.Elapsed.TotalSeconds -gt $Timeout) {
            [Console]::Error.WriteLine("ui.ps1: timed out after $Timeout s")
            exit 124
        }
        Start-Sleep -Milliseconds 30
    }
    # antivirus may hold a freshly written file for a moment
    $code = $null
    for ($i = 0; $i -lt 50 -and $null -eq $code; $i++) {
        try { $code = [int]([IO.File]::ReadAllText("$dir\code.txt").Trim()) } catch { Start-Sleep -Milliseconds 50 }
    }
    # Shared read: a program the command launched (start "" app.exe) may have inherited these handles.
    function Relay([string]$path, $to) {
        $f = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
        try { $f.CopyTo($to) } finally { $f.Dispose() }
        $to.Flush()
    }
    Relay "$dir\out.txt" ([Console]::OpenStandardOutput())
    Relay "$dir\err.txt" ([Console]::OpenStandardError())
} finally {
    if ($name) { Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue }
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
}
exit $code
