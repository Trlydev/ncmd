# Run a command line inside the logged-in desktop session and relay its stdout/stderr/exit code.
# SSH sessions have no desktop, so window/input/clipboard/screenshot tests must go through this.
#   powershell -File C:\ncmd\ui.ps1 -B64 <base64 of UTF-8 command line> [-Elevated] [-Timeout 60]
param([string]$B64, [string]$Command, [switch]$Elevated, [int]$Timeout = 60)
$ErrorActionPreference = 'Stop'
if ($B64) { $Command = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($B64)) }
if (-not $Command) { throw "no command given" }

$user = (Get-CimInstance Win32_ComputerSystem).UserName
if (-not $user) { [Console]::Error.WriteLine("ui.ps1: nobody is logged in at the console"); exit 125 }

$id = [guid]::NewGuid().ToString('N').Substring(0, 8)
$dir = "C:\ncmd\run\$id"
New-Item -ItemType Directory -Force $dir | Out-Null
$job = "@echo off`r`nchcp 65001 >nul`r`ncd /d C:\ncmd`r`n$Command > `"$dir\out.txt`" 2> `"$dir\err.txt`"`r`n" +
       "echo %ERRORLEVEL%> `"$dir\code.tmp`"`r`nmove /y `"$dir\code.tmp`" `"$dir\code.txt`" >nul`r`n"
[IO.File]::WriteAllText("$dir\job.cmd", $job, (New-Object Text.UTF8Encoding $false))

# conhost --headless: no console window, so the test doesn't steal focus from the window under test.
$action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\conhost.exe" `
    -Argument "--headless `"$env:SystemRoot\System32\cmd.exe`" /c `"$dir\job.cmd`""
$level = if ($Elevated) { 'Highest' } else { 'Limited' }
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel $level
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit (New-TimeSpan -Minutes 30) -MultipleInstances Parallel
$name = "ncmd-ui-$id"
Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings | Out-Null
try {
    Start-ScheduledTask -TaskName $name
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path "$dir\code.txt")) {
        if ($sw.Elapsed.TotalSeconds -gt $Timeout) {
            [Console]::Error.WriteLine("ui.ps1: timed out after $Timeout s")
            Stop-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
            exit 124
        }
        Start-Sleep -Milliseconds 50
    }
    $code = [int]((Get-Content "$dir\code.txt" -Raw).Trim())
    $stdout = [Console]::OpenStandardOutput()
    $b = [IO.File]::ReadAllBytes("$dir\out.txt"); $stdout.Write($b, 0, $b.Length); $stdout.Flush()
    $stderr = [Console]::OpenStandardError()
    $b = [IO.File]::ReadAllBytes("$dir\err.txt"); $stderr.Write($b, 0, $b.Length); $stderr.Flush()
} finally {
    Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
}
exit $code
