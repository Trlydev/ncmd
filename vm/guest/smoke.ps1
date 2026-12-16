# ncmd smoke test — runs INSIDE the VM's desktop session (vm/vm.sh test).
# Every check verifies the effect independently (Win32 via P/Invoke, .NET, PowerShell), not via ncmd's own output.
# Output: one PASS/FAIL/SKIP line per check, then a summary. Exit code = number of failures.
param([string]$Only = '', [string]$Exe = 'C:\ncmd\ncmd.exe')
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$env:NCMD_LOG_FILE = 'C:\ncmd\run\smoke.log'
$env:NCMD_VERBOSE = '1'   # full API trace goes to the log; failures print the relevant lines
Remove-Item $env:NCMD_LOG_FILE -ErrorAction SilentlyContinue
$tmp = "C:\ncmd\run\smoke"
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $tmp | Out-Null

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Text; using System.Runtime.InteropServices;
public static class W {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
    [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
    [DllImport("user32.dll")] static extern bool GetLayeredWindowAttributes(IntPtr h, out uint key, out byte alpha, out uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT p);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int n);
    public struct POINT { public int X, Y; }
    public static bool Topmost(IntPtr h) { return (GetWindowLong(h, -20) & 0x8) != 0; }
    public static int Alpha(IntPtr h) { uint k, f; byte a; if ((GetWindowLong(h, -20) & 0x80000) == 0) return 255; GetLayeredWindowAttributes(h, out k, out a, out f); return a; }
    public static string Text(IntPtr h) { var s = new StringBuilder(512); GetWindowText(h, s, 512); return s.ToString(); }
    public static RECT Frame(IntPtr h) { RECT r; DwmGetWindowAttribute(h, 9, out r, 16); return r; }
    public static string Cursor() { POINT p; GetCursorPos(out p); return p.X + " " + p.Y; }
    [DllImport("user32.dll")] public static extern bool RegisterHotKey(IntPtr h, int id, uint mods, uint vk);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out RECT r);
    public static string Client(IntPtr h) { RECT r; GetClientRect(h, out r); return (r.R - r.L) + "x" + (r.B - r.T); }
    [DllImport("user32.dll")] public static extern bool UnregisterHotKey(IntPtr h, int id);
}
'@

$script:pass = 0; $script:fail = 0; $script:skip = 0; $script:failed = @()
function Check([string]$name, [scriptblock]$body) {
    if ($Only -and $name -notlike "*$Only*") { return }
    try {
        $r = & $body
        if ($r -is [string] -and $r.StartsWith('SKIP')) { $script:skip++; Write-Output "SKIP  $name  ($r)"; return }
        if ($r -eq $false) { throw "check returned false" }
        $script:pass++; Write-Output "PASS  $name"
    } catch {
        $script:fail++; $script:failed += $name
        Write-Output "FAIL  $name  -- $($_.Exception.Message)"
    }
}
function Assert($cond, [string]$msg) { if (-not $cond) { throw $msg } }

# Run ncmd; returns stdout (trimmed). $global:rc = exit code, $global:err = stderr.
function N {
    $a = $args | ForEach-Object { "$_" }
    $p = New-Object Diagnostics.Process
    $p.StartInfo.FileName = $Exe
    $p.StartInfo.Arguments = ($a | ForEach-Object { if ($_ -eq '' -or $_ -match '[\s"]') { '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' } else { $_ } }) -join ' '
    $p.StartInfo.UseShellExecute = $false
    $p.StartInfo.RedirectStandardOutput = $true; $p.StartInfo.RedirectStandardError = $true
    $p.StartInfo.StandardOutputEncoding = [Text.Encoding]::UTF8; $p.StartInfo.StandardErrorEncoding = [Text.Encoding]::UTF8
    $p.StartInfo.CreateNoWindow = $true
    [void]$p.Start()
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(30000)) { $p.Kill(); throw "ncmd $($a -join ' ') timed out" }
    $global:rc = $p.ExitCode; $global:err = $e.Result.Trim()
    return $o.Result.TrimEnd()
}
# Run ncmd and require exit 0.
function N0 { $o = N @args; if ($global:rc -ne 0) { throw "ncmd $($args -join ' ') -> exit $global:rc : $global:err" }; return $o }
# ncmd ... --json, parsed and enumerated
function J { (N0 @args --json) | ConvertFrom-Json | ForEach-Object { $_ } }
# Start ncmd without waiting — hidden, like a hotkey tool would (exercises the hidden-start case)
function NStart {
    $q = ($args | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { "$_" } }) -join ' '
    Start-Process $Exe -ArgumentList $q -PassThru -WindowStyle Hidden
}

function WaitFor([scriptblock]$cond, [int]$ms = 5000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # a condition that throws (e.g. clipboard busy because the command under test is writing it) = not yet
    while ($sw.ElapsedMilliseconds -lt $ms) { try { if (& $cond) { return $true } } catch {}; Start-Sleep -Milliseconds 50 }
    return $false
}

# A plain Win32 (WinForms) test window: textbox on top, click/wheel area below. On close it writes
# its textbox text and the mouse events it saw to $tmp\<title>.txt
function TestWindow([string]$title) {
    $code = @"
Add-Type -AssemblyName System.Windows.Forms
`$f = New-Object Windows.Forms.Form -Property @{ Text = '$title'; Width = 500; Height = 400; StartPosition = 'Manual'; Left = 100; Top = 100 }
`$t = New-Object Windows.Forms.TextBox -Property @{ Multiline = `$true; Dock = 'Top'; Height = 120 }
`$f.Controls.Add(`$t)
`$script:ev = New-Object Collections.Generic.List[string]
`$f.Add_MouseClick({ `$script:ev.Add('click:' + `$_.Button) })
`$f.Add_MouseDoubleClick({ `$script:ev.Add('dbl:' + `$_.Button) })
`$f.Add_MouseWheel({ `$script:ev.Add('wheel:' + `$_.Delta) })
`$f.Add_FormClosing({ [IO.File]::WriteAllText('$tmp\$title.txt', `$t.Text + [char]10 + (`$script:ev -join ','), [Text.Encoding]::UTF8) })
`$f.Add_Shown({ `$f.Activate(); `$t.Focus() })
[Windows.Forms.Application]::Run(`$f)
"@
    $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    $p = Start-Process powershell -ArgumentList "-NoProfile -WindowStyle Hidden -EncodedCommand $enc" -PassThru
    $script:proc = $p
    WaitFor { $o = N win info "exact:$title"; if ($global:rc -eq 0) { $script:hw = [IntPtr][Convert]::ToInt64(@($o | ConvertFrom-Json | ForEach-Object { $_ })[0].hwnd, 16); $true } else { $false } } 15000 | Out-Null
    Assert ($script:hw -and [W]::IsWindow($script:hw)) "test window '$title' did not appear"
    Start-Sleep -Milliseconds 300
    return $script:hw
}
function Closed([string]$title) {
    $f = "$tmp\$title.txt"
    Assert (WaitFor { Test-Path $f } 5000) "test window did not report on close"
    Start-Sleep -Milliseconds 100
    return [IO.File]::ReadAllText($f, [Text.Encoding]::UTF8)
}

# ======================================================================== basics
Check 'version' { (N0 --version) -match '^ncmd \d' }
Check 'help' { (N0 --help) -match 'Usage' }
Check 'bad args exit 2' { N nosuchcommand | Out-Null; $global:rc -eq 2 }
Check 'diag' { $o = N0 diag; ($o -match 'monitors:') -and ($o -match 'audio:') }
Check 'log path/show' { (N0 log path) -eq $env:NCMD_LOG_FILE -and ((N0 log show -n 5) -match 'INFO') }
Check 'wait 300' { $sw = [Diagnostics.Stopwatch]::StartNew(); N0 wait 300 | Out-Null; $sw.ElapsedMilliseconds -ge 290 }

# ======================================================================== clipboard
Check 'clip set/get unicode' { N0 clip set 'héllo wörld ✓ 👋' | Out-Null; [Windows.Forms.Clipboard]::GetText() -eq 'héllo wörld ✓ 👋' }
Check 'clip get reads external' { [Windows.Forms.Clipboard]::SetText('from .NET'); (N0 clip get) -eq 'from .NET' }
Check 'clip to-file/from-file' {
    [Windows.Forms.Clipboard]::SetText("line1`r`nline2"); N0 clip to-file "$tmp\c.txt" | Out-Null
    Assert ((Get-Content "$tmp\c.txt" -Raw) -eq "line1`r`nline2") "to-file content wrong"
    Set-Content "$tmp\d.txt" 'from file' -NoNewline; N0 clip from-file "$tmp\d.txt" | Out-Null
    [Windows.Forms.Clipboard]::GetText() -eq 'from file'
}
Check 'clip clear' { [Windows.Forms.Clipboard]::SetText('x'); N0 clip clear | Out-Null; -not [Windows.Forms.Clipboard]::ContainsText() }

# ======================================================================== audio
Check 'vol devices --json' { @(J vol devices).Count -ge 1 }
Check 'vol set/get' { N0 vol set 37 | Out-Null; (N0 vol get) -match '^37% ' }
Check 'vol change' { N0 vol set 40 | Out-Null; N0 vol change 5 | Out-Null; Assert ((N0 vol get) -match '^45%') "after +5"; N0 vol change -10 | Out-Null; (N0 vol get) -match '^35%' }
Check 'vol mute on/off/toggle' {
    N0 vol mute on | Out-Null; Assert ((J vol get).muted) "not muted"
    N0 vol mute toggle | Out-Null; Assert (-not (J vol get).muted) "toggle failed"
    N0 vol mute off | Out-Null; -not (J vol get).muted
}
Check 'vol mic get' { N vol get --mic | Out-Null; if ($global:rc -ne 0) { "SKIP no capture device: $global:err" } else { $true } }
Check 'vol default' { $d = @(J vol devices | Where-Object { $_.kind -eq 'playback' })[0]; N0 vol default $d.name | Out-Null; (J vol devices | Where-Object { $_.name -eq $d.name -and $_.kind -eq 'playback' }).default }
Check 'vol apps' { J vol apps | Out-Null; $true }

# ======================================================================== processes / exec
Check 'proc list/exists' { Assert ((N0 proc list explorer) -match 'explorer.exe') "list"; N proc exists explorer.exe | Out-Null; Assert ($global:rc -eq 0) "exists"; N proc exists nosuch_proc_xyz | Out-Null; $global:rc -eq 1 }
Check 'proc priority/kill' {
    $p = Start-Process ping -ArgumentList '-n 60 127.0.0.1' -PassThru -WindowStyle Hidden
    N0 proc priority $p.Id below | Out-Null; $p.Refresh(); Assert ($p.PriorityClass -eq 'BelowNormal') "priority is $($p.PriorityClass)"
    N0 proc kill $p.Id | Out-Null; $p.WaitForExit(3000)
}
Check 'proc kill --tree' {
    $p = Start-Process cmd -ArgumentList '/c ping -n 60 127.0.0.1' -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 500
    $child = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" | Where-Object Name -eq 'PING.EXE'
    N0 proc kill $p.Id --tree | Out-Null
    Start-Sleep -Milliseconds 300
    -not (Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue)
}
Check 'proc kill --tree spares reused-pid "children"' {
    # An orphan keeps its dead parent's pid as "parent id". When Windows hands that pid to a new
    # process, `kill --tree` on the new one must not take the orphan along.
    $orphan = Start-Process cmd -ArgumentList '/c start "" /b ping -n 120 127.0.0.1 & exit' -PassThru -WindowStyle Hidden
    $orphan.WaitForExit(); Start-Sleep -Milliseconds 300
    $ping = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($orphan.Id) and Name='PING.EXE'"
    Assert $ping "setup: no orphaned ping"
    $reuse = $null; $tries = @()
    for ($i = 0; $i -lt 300 -and -not $reuse; $i++) {
        $p = Start-Process cmd -ArgumentList '/c ping -n 60 127.0.0.1 >nul' -PassThru -WindowStyle Hidden
        if ($p.Id -eq $orphan.Id) { $reuse = $p } else { $tries += $p }
    }
    $tries | % { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
    if (-not $reuse) { Stop-Process -Id $ping.ProcessId -Force; return "SKIP Windows didn't reuse pid $($orphan.Id) within 300 processes" }
    N0 proc kill $reuse.Id --tree | Out-Null
    $alive = [bool](Get-Process -Id $ping.ProcessId -ErrorAction SilentlyContinue)
    Stop-Process -Id $ping.ProcessId -Force -ErrorAction SilentlyContinue
    Assert $alive "the orphan was killed as a fake child"
    -not (Get-Process -Id $reuse.Id -ErrorAction SilentlyContinue)
}
Check 'proc wait-close timeout' { $p = Start-Process ping -ArgumentList '-n 30 127.0.0.1' -PassThru -WindowStyle Hidden; N proc wait-close $p.Id --timeout 300 | Out-Null; $r = $global:rc; $p.Kill(); $r -eq 1 }
Check 'exec --wait exit code' { N exec --wait --show hidden cmd /c exit 7 | Out-Null; $global:rc -eq 7 }
Check 'exec args with spaces' { N0 exec --wait --show hidden cmd /c "echo a b> `"$tmp\e.txt`"" | Out-Null; (Get-Content "$tmp\e.txt" -Raw).Trim() -eq 'a b' }

# ======================================================================== scripting
Check 'script file' { Set-Content "$tmp\s.txt" "# comment`nncmd clip set 'from script'`nwait 10"; N0 script "$tmp\s.txt" | Out-Null; [Windows.Forms.Clipboard]::GetText() -eq 'from script' }
Check 'script error has line no' { Set-Content "$tmp\s2.txt" "wait 1`nbogus"; N script "$tmp\s2.txt" | Out-Null; ($global:rc -ne 0) -and ($global:err -match ':2') }
Check 'repeat' { $sw = [Diagnostics.Stopwatch]::StartNew(); N0 repeat 3 --interval 100 '--' wait 1 | Out-Null; $sw.ElapsedMilliseconds -ge 200 }

# ======================================================================== windows
$T = 'ncmd-test-A'
Check 'win wait/exists' {
    N win wait nosuch-window-xyz --timeout 300 | Out-Null; Assert ($global:rc -eq 1) "wait timeout should exit 1"
    $script:A = TestWindow $T
    N win exists $T | Out-Null; Assert ($global:rc -eq 0) "exists"
    N win exists nosuch-window-xyz | Out-Null; $global:rc -eq 1
}
Check 'win list contains' { @(J win list | Where-Object { $_.title -eq $T }).Count -eq 1 }
Check 'win selectors' {
    $h = '0x{0:x}' -f $A.ToInt64()
    foreach ($s in "exact:$T", "title:test-a", "hwnd:$h", "process:powershell", "pid:$($script:proc.Id)") {
        $o = @(J win info $s)[0]
        Assert ($o.hwnd -eq $h) "selector $s matched $($o.hwnd) '$($o.title)'"
    }
    $true
}
Check 'win activate' {
    N0 win activate $T | Out-Null
    if (WaitFor { [W]::GetForegroundWindow() -eq $A }) { return $true }
    $fg = [W]::GetForegroundWindow()
    throw "foreground is 0x{0:x} '{1}'; trace: {2}" -f $fg.ToInt64(), [W]::Text($fg), (($global:err -split "`n" | Select-String 'activate') -join ' / ')
}
foreach ($fly in @(@('Search', 'win+s'), @('Start', 'win'))) {
    Check "win activate over $($fly[0]) flyout" {
        N0 key $fly[1] | Out-Null
        Assert (WaitFor { $f = [W]::GetForegroundWindow(); $f -ne $A -and ((N win info active) -match 'CoreWindow') } 4000) "$($fly[0]) did not open"
        N0 win activate $T | Out-Null
        if (WaitFor { [W]::GetForegroundWindow() -eq $A }) { return $true }
        throw "foreground is '{0}'" -f [W]::Text([W]::GetForegroundWindow())
    }
}
foreach ($how in 'alt', 'click') {
    Check "win activate fallback: $how" {
        N0 key win+d | Out-Null; Start-Sleep -Milliseconds 700      # desktop in front
        N0 mouse move 700 600 | Out-Null
        $env:NCMD_TEST_ACTIVATE = $how
        try { N0 win activate $T | Out-Null } finally { Remove-Item Env:NCMD_TEST_ACTIVATE }
        Assert (WaitFor { [W]::GetForegroundWindow() -eq $A }) "fallback '$how' did not activate"
        [W]::Cursor() -eq '700 600'   # the click fallback must put the mouse back
    }
}
Check 'win move (visible frame)' { N0 win move $T 200 150 | Out-Null; $r = [W]::Frame($A); ($r.L -eq 200) -and ($r.T -eq 150) }
Check 'win resize' { N0 win resize $T 640 480 | Out-Null; $r = [W]::Frame($A); (($r.R - $r.L) -eq 640) -and (($r.B - $r.T) -eq 480) }
Check 'win set-pos' { N0 win set-pos $T 10 20 300 250 | Out-Null; $r = [W]::Frame($A); "$($r.L) $($r.T) $($r.R - $r.L) $($r.B - $r.T)" -eq '10 20 300 250' }
Check 'win center' {
    N0 win center $T | Out-Null; $r = [W]::Frame($A); $wa = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
    ([Math]::Abs(($r.L + $r.R) / 2 - ($wa.Left + $wa.Width / 2)) -le 1) -and ([Math]::Abs(($r.T + $r.B) / 2 - ($wa.Top + $wa.Height / 2)) -le 1)
}
Check 'win top on/off' { N0 win top $T on | Out-Null; Assert ([W]::Topmost($A)) "not topmost"; N0 win top $T off | Out-Null; -not [W]::Topmost($A) }
Check 'win opacity' { N0 win opacity $T 50 | Out-Null; Assert ([Math]::Abs([W]::Alpha($A) - 127) -le 1) "alpha $([W]::Alpha($A))"; N0 win opacity $T 100 | Out-Null; [W]::Alpha($A) -eq 255 }
Check 'win min/restore/max' {
    N0 win min $T | Out-Null; Assert (WaitFor { [W]::IsIconic($A) }) "not minimized"
    N0 win restore $T | Out-Null; Assert (WaitFor { -not [W]::IsIconic($A) }) "not restored"
    N0 win max $T | Out-Null; Assert (WaitFor { [W]::IsZoomed($A) }) "not maximized"
    N0 win restore $T | Out-Null; WaitFor { -not [W]::IsZoomed($A) }
}
Check 'win hide/show' { N0 win hide $T | Out-Null; Assert (-not [W]::IsWindowVisible($A)) "still visible"; N0 win show $T | Out-Null; [W]::IsWindowVisible($A) }
Check 'win set-title' { N0 win set-title $T 'ncmd-test-B' | Out-Null; $ok = [W]::Text($A) -eq 'ncmd-test-B'; N0 win set-title ncmd-test-B $T | Out-Null; $ok }
Check 'win flash' { N0 win flash $T --count 2 | Out-Null; $true }
Check 'win info active' { N0 win activate $T | Out-Null; Start-Sleep -Milliseconds 200; @(J win info active)[0].title -eq $T }

# ======================================================================== input
Check 'mouse move/pos' { N0 mouse move 321 234 | Out-Null; Assert ([W]::Cursor() -eq '321 234') "cursor at $([W]::Cursor())"; (N0 mouse pos) -eq '321 234' }
Check 'mouse move-by' { N0 mouse move 300 300 | Out-Null; N0 mouse move-by -20 15 | Out-Null; [W]::Cursor() -eq '280 315' }
Check 'type unicode + keys' {
    N0 win set-pos $T 100 100 500 400 | Out-Null; N0 win activate $T | Out-Null; Start-Sleep -Milliseconds 300
    N0 type 'héllo wörld ✓ 👋 日本' | Out-Null
    N0 key enter | Out-Null
    N0 type 'abc' | Out-Null
    N0 key backspace | Out-Null
    N0 key shift+x | Out-Null
    $true
}
Check 'mouse click/double/right/wheel' {
    $r = [W]::Frame($A); $cx = [int](($r.L + $r.R) / 2); $cy = $r.B - 60   # below the textbox
    N0 mouse click left --at $cx $cy | Out-Null; Start-Sleep -Milliseconds 150
    N0 mouse click right | Out-Null; Start-Sleep -Milliseconds 600
    N0 mouse click left --double | Out-Null; Start-Sleep -Milliseconds 150
    N0 mouse scroll -1 | Out-Null; Start-Sleep -Milliseconds 150
    $true
}
Check 'win close + input results' {
    N0 win close $T | Out-Null
    $out = Closed $T
    Assert (WaitFor { -not [W]::IsWindow($A) }) "window still open"
    $lines = $out -split "`n"
    Assert ($out.StartsWith("héllo wörld ✓ 👋 日本`r`nabX")) "textbox got: [$($lines[0..1] -join ' | ')]"
    $ev = $lines[-1]
    Assert ($ev -match 'click:Left') "no left click in [$ev]"
    Assert ($ev -match 'click:Right') "no right click in [$ev]"
    Assert ($ev -match 'dbl:Left') "no double click in [$ev]"
    Assert ($ev -match 'wheel:-120') "no wheel in [$ev]"
    $true
}
Check 'key hotkey (win+r opens Run)' {
    N0 key win+r | Out-Null
    $ok = WaitFor { N win exists class:'#32770' | Out-Null; $global:rc -eq 0 -and (@(J win info active)[0].title -eq 'Run') } 4000
    N0 key esc | Out-Null; $ok
}
Check 'msgbox returns button' {
    $p = NStart msgbox 'Proceed?' --title ncmd-test-mb --buttons yesno
    Assert (WaitFor { N win exists exact:ncmd-test-mb | Out-Null; $global:rc -eq 0 } 5000) "msgbox did not appear"
    N0 win activate exact:ncmd-test-mb | Out-Null; Start-Sleep -Milliseconds 200; N0 key n | Out-Null
    Assert ($p.WaitForExit(5000)) "msgbox did not close"; $p.ExitCode -eq 7
}
Check 'confirm runs command on yes' {
    [Windows.Forms.Clipboard]::SetText('before')
    $p = NStart confirm 'Run it?' --title ncmd-test-cf '--' clip set confirmed
    Assert (WaitFor { N win exists exact:ncmd-test-cf | Out-Null; $global:rc -eq 0 } 5000) "confirm box did not appear"
    N0 win activate exact:ncmd-test-cf | Out-Null; Start-Sleep -Milliseconds 200; N0 key y | Out-Null
    Assert ($p.WaitForExit(5000)) "did not exit"; [Windows.Forms.Clipboard]::GetText() -eq 'confirmed'
}

# ======================================================================== display / screen
Check 'monitor list/modes' { Assert (@(J monitor list).Count -ge 1) "no monitors"; @(J monitor modes).Count -ge 1 }
Check 'screenshot full' {
    N0 screenshot "$tmp\full.png" | Out-Null; $img = [Drawing.Image]::FromFile("$tmp\full.png")
    $vs = [Windows.Forms.SystemInformation]::VirtualScreen; $ok = ($img.Width -eq $vs.Width) -and ($img.Height -eq $vs.Height); $img.Dispose(); $ok
}
Check 'screenshot region' { N0 screenshot "$tmp\r.png" --region 10 20 123 45 | Out-Null; $img = [Drawing.Image]::FromFile("$tmp\r.png"); $ok = "$($img.Width)x$($img.Height)" -eq '123x45'; $img.Dispose(); $ok }
Check 'screenshot to clipboard' { [Windows.Forms.Clipboard]::Clear(); N0 screenshot --clipboard --region 0 0 50 40 | Out-Null; $i = [Windows.Forms.Clipboard]::GetImage(); $i -and $i.Width -eq 50 -and $i.Height -eq 40 }
Check 'get-pixel matches screenshot' {
    N0 screenshot "$tmp\p.png" --region 5 5 1 1 | Out-Null; $b = New-Object Drawing.Bitmap "$tmp\p.png"; $c = $b.GetPixel(0, 0); $b.Dispose()
    $o = N0 get-pixel 5 5; $o.StartsWith(('#{0:X2}{1:X2}{2:X2}' -f $c.R, $c.G, $c.B))
}
Check 'set-display change + restore' {
    $cur = @(J monitor list)[0]
    $alt = J monitor modes | Where-Object { $_.width -ne $cur.width -and $_.width -ge 800 } | Select-Object -First 1
    if (-not $alt) { return 'SKIP only one mode available' }
    N0 set-display "$($alt.width)x$($alt.height)" --temp | Out-Null
    $now = @(J monitor list)[0]
    N0 set-display "$($cur.width)x$($cur.height)" --temp | Out-Null
    Assert ($now.width -eq $alt.width) "width is $($now.width), wanted $($alt.width)"
    @(J monitor list)[0].width -eq $cur.width
}
Check 'brightness (no panel in VM)' { N brightness get | Out-Null; if ($global:rc -eq 0) { $true } else { "SKIP $global:err" } }

# ======================================================================== misc
Check 'notify' { N0 notify 'ncmd test' 'hello from the smoke test' --timeout 1500 | Out-Null; $true }
Check 'beep/sys sound + aliases' { N0 beep 800 50 | Out-Null; N0 beep --sys asterisk | Out-Null; N0 beep --sys exclamation | Out-Null; $true }
Check 'speak' { N speak 'test' --volume 0 | Out-Null; if ($global:rc -eq 0) { $true } else { "SKIP no SAPI voice: $global:err" } }
Check 'empty-bin' { N0 empty-bin | Out-Null; $true }
Check 'keep-awake 1s' { N0 keep-awake 1 | Out-Null; $true }
Check 'delayed shutdown + abort' {
    N0 shutdown --delay 300 --message 'ncmd smoke test' | Out-Null
    Start-Sleep -Milliseconds 500
    N0 abort-shutdown | Out-Null
    # a second abort must fail: nothing pending any more
    N abort-shutdown | Out-Null; $global:rc -ne 0
}

# ======================================================================== v0.3.0: registry
$RK = 'HKCU\Software\ncmd-smoke'; $PK = 'HKCU:\Software\ncmd-smoke'
Remove-Item $PK -Recurse -ErrorAction SilentlyContinue
Check 'reg set/get types' {
    N0 reg set $RK Str 'hello wörld' | Out-Null
    N0 reg set $RK Num 0x2A --type dword | Out-Null
    N0 reg set $RK Big 5000000000 --type qword | Out-Null
    N0 reg set $RK Lst a 'b c' d --type multi | Out-Null
    N0 reg set $RK Bin 'de ad BE EF' --type binary | Out-Null
    N0 reg set $RK Exp '%SystemRoot%\x' --type expand | Out-Null
    N0 reg set $RK '@' 'default value' | Out-Null
    $p = Get-ItemProperty $PK
    Assert ($p.Str -eq 'hello wörld') "Str=$($p.Str)"
    Assert ($p.Num -eq 42) "Num=$($p.Num)"
    Assert ($p.Big -eq 5000000000) "Big=$($p.Big)"
    Assert (($p.Lst -join '|') -eq 'a|b c|d') "Lst=$($p.Lst -join '|')"
    Assert ((($p.Bin | % { '{0:x2}' -f $_ }) -join '') -eq 'deadbeef') "Bin"
    Assert ((Get-Item $PK).GetValueKind('Exp') -eq 'ExpandString') "Exp kind"
    Assert ($p.'(default)' -eq 'default value') "default=$($p.'(default)')"
    Assert ((N0 reg get $RK Num) -eq '42') "get Num"
    Assert ((N0 reg get $RK Lst) -eq "a`nb c`nd") "get Lst"
    (J reg get $RK Str).data -eq 'hello wörld'
}
Check 'reg list/exists' {
    N0 reg set "$RK\Sub" x 1 | Out-Null
    $l = (N0 reg list $RK --json) | ConvertFrom-Json
    Assert ($l.subkeys -contains 'Sub') "subkeys: $($l.subkeys)"
    Assert (@($l.values).Count -eq 7) "values: $(@($l.values).Count)"
    N reg exists $RK Num | Out-Null; Assert ($global:rc -eq 0) "exists value"
    N reg exists $RK Nope | Out-Null; Assert ($global:rc -eq 1) "missing value"
    N reg exists "$RK\Nope" | Out-Null; $global:rc -eq 1
}
Check 'reg del value/tree' {
    N0 reg del $RK Num | Out-Null
    Assert ($null -eq (Get-ItemProperty $PK).Num) "Num still there"
    N reg del $RK | Out-Null; Assert ($global:rc -ne 0 -and $global:err -match 'tree') "del without value must refuse: $global:err"
    N0 reg del $RK --tree | Out-Null
    -not (Test-Path $PK)
}
Check 'reg errors are friendly' {
    N reg set 'HKLM\SOFTWARE\ncmd-smoke' x 1 | Out-Null
    Assert ($global:rc -ne 0 -and $global:err -match 'elevated') "HKLM write as normal user: $global:err"
    N reg get 'Software\X' | Out-Null
    ($global:rc -ne 0) -and ($global:err -match 'registry root')
}

# ======================================================================== INI
Check 'ini set/get/del' {
    $f = "$tmp\t.ini"
    N0 ini set $f General Theme dark | Out-Null
    N0 ini set $f General Size 12 | Out-Null
    N0 ini set $f Other Key 'a value' | Out-Null
    Assert ((N0 ini get $f General Theme) -eq 'dark') "get"
    N ini get $f General Nope | Out-Null; Assert ($global:rc -eq 1) "missing key -> exit 1"
    N0 ini del $f General Theme | Out-Null
    $c = Get-Content $f -Raw
    Assert ($c -notmatch 'Theme' -and $c -match 'Size=12') "after del key: $c"
    N0 ini del $f Other | Out-Null
    (Get-Content $f -Raw) -notmatch 'Other'
}

# ======================================================================== shortcuts / recycle / refresh
$wsh = New-Object -ComObject WScript.Shell
Check 'shortcut to program' {
    $p = N0 shortcut notepad.exe $tmp --name 'My Notepad' --args 'x.txt' --icon 'shell32.dll,4' --description 'test' --show max
    $l = $wsh.CreateShortcut("$tmp\My Notepad.lnk")
    Assert ($p -eq "$tmp\My Notepad.lnk") "printed $p"
    ($l.TargetPath -match 'notepad.exe$') -and ($l.Arguments -eq 'x.txt') -and ($l.Description -eq 'test') -and ($l.WindowStyle -eq 3) -and ($l.IconLocation -match 'shell32.dll,4')
}
Check 'shortcut to URL' {
    N0 shortcut https://example.com/page $tmp | Out-Null
    (Get-Content "$tmp\example.com.url" -Raw) -match 'URL=https://example.com/page'
}
Check 'shortcut running an ncmd command' {
    N0 shortcut --ncmd 'vol mute' $tmp --hotkey ctrl+alt+m | Out-Null
    $l = $wsh.CreateShortcut("$tmp\ncmd vol mute.lnk")
    ($l.TargetPath -match 'conhost.exe$') -and ($l.Arguments -match '--headless ".*ncmd.exe" vol mute') -and ($l.Hotkey -eq 'Alt+Ctrl+M')
}
Check 'shortcut to desktop keyword' {
    $p = N0 shortcut notepad.exe desktop --name 'ncmd-smoke'
    $ok = (Test-Path $p) -and ($p -like "$([Environment]::GetFolderPath('Desktop'))*"); Remove-Item $p; $ok
}
Check 'recycle' {
    Set-Content "$tmp\trash-me.txt" 'x'; New-Item -ItemType Directory "$tmp\trash-dir" | Out-Null
    N0 recycle "$tmp\trash-me.txt" "$tmp\trash-dir" | Out-Null
    Assert (-not (Test-Path "$tmp\trash-me.txt") -and -not (Test-Path "$tmp\trash-dir")) "still on disk"
    $bin = (New-Object -ComObject Shell.Application).Namespace(10).Items() | % { $_.Name }
    Assert (($bin -contains 'trash-me.txt') -or ($bin -contains 'trash-me')) "not in recycle bin: $bin"
    N recycle "$tmp\does-not-exist" | Out-Null; $global:rc -ne 0
}
Check 'refresh' { N0 refresh | Out-Null; N0 refresh env | Out-Null; $true }

# ======================================================================== processes
Check 'proc suspend/resume' {
    $p = Start-Process ping -ArgumentList '-n 60 127.0.0.1' -PassThru -WindowStyle Hidden; Start-Sleep -Milliseconds 300
    N0 proc suspend $p.Id | Out-Null
    $p.Refresh(); $s = @($p.Threads | ? { $_.WaitReason -eq 'Suspended' }).Count
    Assert ($s -eq $p.Threads.Count) "$s of $($p.Threads.Count) threads suspended"
    N0 proc resume $p.Id | Out-Null
    $p.Refresh(); $s = @($p.Threads | ? { $_.ThreadState -eq 'Wait' -and $_.WaitReason -eq 'Suspended' }).Count
    $p.Kill(); $s -eq 0
}
Check 'proc affinity' {
    $p = Start-Process ping -ArgumentList '-n 60 127.0.0.1' -PassThru -WindowStyle Hidden
    N0 proc affinity $p.Id 0 | Out-Null; $p.Refresh(); $a = [int64]$p.ProcessorAffinity
    $shown = N0 proc affinity $p.Id
    $p.Kill()
    Assert ($a -eq 1) "affinity mask $a"; $shown -match 'cpus 0$'
}

# ======================================================================== play
$wav = "$env:SystemRoot\Media\Windows Ding.wav"
Check 'play wav (blocks until done)' { $sw = [Diagnostics.Stopwatch]::StartNew(); N0 play $wav --volume 5 | Out-Null; $sw.ElapsedMilliseconds -ge 300 }
Check 'play --for stops early' {
    $sw = [Diagnostics.Stopwatch]::StartNew(); N0 play "$env:SystemRoot\Media\Alarm01.wav" --for 400 --volume 5 | Out-Null
    ($sw.ElapsedMilliseconds -ge 350) -and ($sw.ElapsedMilliseconds -lt 2500)
}
Check 'play --background is really audible (audio session appears)' {
    $sw = [Diagnostics.Stopwatch]::StartNew(); N0 play "$env:SystemRoot\Media\Alarm01.wav" --background --loop --for 4000 --volume 5 | Out-Null
    Assert ($sw.ElapsedMilliseconds -lt 1500) "background didn't return quickly"
    $seen = WaitFor { @(J vol apps | ? { $_.process -like 'ncmd*' }).Count -gt 0 } 3000
    Get-CimInstance Win32_Process -Filter "Name='ncmd.exe'" | ? { $_.CommandLine -match ' play ' } | % { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    $seen
}
Check 'play missing file' { N play "$tmp\nope.mp3" | Out-Null; ($global:rc -ne 0) -and ($global:err -match 'no such file') }

# ======================================================================== v0.4.0: hotkeys (needs the agent)
foreach ($k in (J hotkey list)) { N hotkey remove $k.keys | Out-Null }
Check 'hotkey add + fire' {
    $o = N0 hotkey add ctrl+alt+f9 clip set 'hotkey fired'
    Assert ($o -match 'ctrl\+alt\+f9\s+ok') "agent report: $o"
    [Windows.Forms.Clipboard]::SetText('before')
    N0 key ctrl+alt+f9 | Out-Null
    WaitFor { [Windows.Forms.Clipboard]::GetText() -eq 'hotkey fired' } 5000
}
Check 'hotkey list' { $l = @(J hotkey list); ($l.Count -eq 1) -and ($l[0].keys -eq 'ctrl+alt+f9') -and ($l[0].command -eq 'clip set "hotkey fired"') }
Check 'hotkey replace same keys' {
    N0 hotkey add alt+ctrl+F9 clip set replaced | Out-Null
    Assert (@(J hotkey list).Count -eq 1) "duplicate entry"
    N0 key ctrl+alt+f9 | Out-Null
    WaitFor { [Windows.Forms.Clipboard]::GetText() -eq 'replaced' } 5000
}
Check 'hotkey taken by another program' {
    # this test process grabs ctrl+alt+f11 first (MOD_ALT=1 | MOD_CONTROL=2, VK_F11=0x7A)
    Assert ([W]::RegisterHotKey([IntPtr]::Zero, 77, 0x3, 0x7A)) "test could not grab ctrl+alt+f11"
    $o = N0 hotkey add ctrl+alt+f11 clip set x
    [W]::UnregisterHotKey([IntPtr]::Zero, 77) | Out-Null
    N0 hotkey remove ctrl+alt+f11 | Out-Null
    $o -match 'ctrl\+alt\+f11\s+FAILED.*already used'
}
Check 'hotkey rejects bad input' {
    N hotkey add m clip clear | Out-Null; Assert ($global:rc -ne 0 -and $global:err -match 'modifier') "single key: $global:err"
    N hotkey add ctrl+alt+f10 nosuchcommand | Out-Null; Assert ($global:rc -ne 0 -and $global:err -match 'not a valid command') "bad cmd: $global:err"
    @(J hotkey list).Count -eq 1
}
Check 'hotkey remove' {
    $o = N0 hotkey remove ctrl+alt+f9
    Assert ($o -match 'no hotkeys') "report: $o"
    [Windows.Forms.Clipboard]::SetText('untouched'); N0 key ctrl+alt+f9 | Out-Null; Start-Sleep -Milliseconds 700
    [Windows.Forms.Clipboard]::GetText() -eq 'untouched'
}

# ======================================================================== media (Windows "now playing")
Check 'media: nothing playing is explained' {
    Get-Process Microsoft.Media.Player -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep -Milliseconds 800
    N media pause | Out-Null; ($global:rc -ne 0) -and ($global:err -match 'nothing is playing')
}
Check 'media info/pause/toggle/stop via Media Player' {
    # the longest sound Windows ships, so it can't end between pause and resume
    $snd = Get-ChildItem "$env:SystemRoot\Media\*.wav" | Sort-Object Length -Descending | Select-Object -First 1
    try {
        N0 exec $snd.FullName | Out-Null
        Assert (WaitFor { (N media info --json) -match '"playing"' } 10000) "Media Player never reported playing"
        $i = J media info
        Assert ($i.app -eq 'Media Player' -and $i.title -eq $snd.BaseName) "info: $($i.app) / $($i.title)"
        N0 media pause | Out-Null; Assert (WaitFor { (J media info).status -eq 'paused' } 3000) "not paused"
        N0 media toggle | Out-Null; Assert (WaitFor { (J media info).status -eq 'playing' } 3000) "toggle didn't resume"
        Assert ((N0 media list) -match 'Media Player') "list"
        N0 media info --app 'media player' | Out-Null
        N media info --app spotify | Out-Null; Assert ($global:rc -ne 0 -and $global:err -match "no media app matching") "--app mismatch"
        N0 media pause | Out-Null
        $true
    } finally {
        Get-Process Microsoft.Media.Player -ErrorAction SilentlyContinue | Stop-Process -Force
        Start-Sleep -Milliseconds 800
    }
}

# ======================================================================== monitor input / agent autostart
Check 'monitor input without DDC/CI is explained' { N monitor input hdmi1 | Out-Null; ($global:rc -ne 0) -and ($global:err -match 'DDC/CI') }
Check 'monitor input rejects unknown names' { N monitor input toaster | Out-Null; ($global:rc -ne 0) -and ($global:err -match 'hdmi1') }
Check 'agent autostart off/on' {
    N0 agent autostart off | Out-Null
    Assert ((N0 agent autostart) -match 'off') "not off"
    $sw = [Diagnostics.Stopwatch]::StartNew(); N0 agent run --logon | Out-Null   # must exit at once when off
    Assert ($sw.ElapsedMilliseconds -lt 3000) "logon start didn't exit"
    N0 agent autostart on | Out-Null
    (N0 agent autostart) -match 'on'
}

# ======================================================================== v0.5.0
Check 'file time set/show/copy' {
    $f = "$tmp\times.txt"; Set-Content $f x; $g = "$tmp\times2.txt"; Set-Content $g y
    N0 file time $f --modified '2020-01-02 03:04:05' --created '2019-05-06 07:08:09' | Out-Null
    $i = Get-Item $f
    Assert ($i.LastWriteTime -eq [datetime]'2020-01-02 03:04:05') "modified = $($i.LastWriteTime)"
    Assert ($i.CreationTime -eq [datetime]'2019-05-06 07:08:09') "created = $($i.CreationTime)"
    Assert ((J file time $f).modified -eq '2020-01-02 03:04:05') "json"
    N0 file time $g --from $f | Out-Null
    Assert ((Get-Item $g).LastWriteTime -eq $i.LastWriteTime) "clone"
    New-Item -ItemType Directory "$tmp\tdir" -Force | Out-Null
    N0 file time "$tmp\tdir" --all '2018-01-01' | Out-Null
    Assert ((Get-Item "$tmp\tdir").LastWriteTime -eq [datetime]'2018-01-01') "folder"
    N file time $f --modified yesterday | Out-Null; ($global:rc -ne 0) -and ($global:err -match '2026-12-16')
}
Check 'image convert / resize / quality / batch' {
    N0 screenshot "$tmp\src.png" --region 0 0 400 300 | Out-Null
    N0 image convert "$tmp\src.png" "$tmp\out.jpg" | Out-Null
    $b = [IO.File]::ReadAllBytes("$tmp\out.jpg"); Assert ($b[0] -eq 0xFF -and $b[1] -eq 0xD8) "not a JPEG"
    $o = N0 image convert "$tmp\src.png" "$tmp\small.png" --width 100
    Assert ($o -match '100x75') "resize keeps aspect: $o"
    N0 image convert "$tmp\src.png" "$tmp\q20.jpg" --quality 20 | Out-Null
    N0 image convert "$tmp\src.png" "$tmp\q95.jpg" --quality 95 | Out-Null
    Assert ((Get-Item "$tmp\q20.jpg").Length -lt (Get-Item "$tmp\q95.jpg").Length) "quality has no effect"
    Copy-Item "$tmp\src.png" "$tmp\b1.png"; Copy-Item "$tmp\src.png" "$tmp\b2.png"
    N0 image convert "$tmp\b1.png" "$tmp\b2.png" --to bmp | Out-Null
    Assert ((Test-Path "$tmp\b1.bmp") -and (Test-Path "$tmp\b2.bmp")) "batch"
    N image convert "$tmp\src.png" "$tmp\x.xyz" | Out-Null; Assert ($global:rc -ne 0) "unknown ext should fail"
    N0 screenshot "$tmp\shot.jpg" --region 0 0 64 48 | Out-Null
    $img = [Drawing.Image]::FromFile("$tmp\shot.jpg"); $ok = ($img.RawFormat.Guid -eq [Drawing.Imaging.ImageFormat]::Jpeg.Guid) -and $img.Width -eq 64; $img.Dispose(); $ok
}
Check 'win click-button (dlg)' {
    $p = NStart msgbox 'Continue?' --title ncmd-test-cb --buttons yesno
    Assert (WaitFor { N win exists exact:ncmd-test-cb | Out-Null; $global:rc -eq 0 } 5000) "no dialog"
    N win click-button exact:ncmd-test-cb maybe | Out-Null
    Assert ($global:rc -ne 0 -and $global:err -match 'buttons: yes, no') "bad name: $global:err"
    N0 win click-button exact:ncmd-test-cb NO | Out-Null
    Assert ($p.WaitForExit(5000)) "dialog didn't close"; $p.ExitCode -eq 7
}
Check 'win toggle-hide / client-size / send-msg' {
    $A2 = TestWindow 'ncmd-test-C'
    N0 win toggle-hide ncmd-test-C | Out-Null; Assert (-not [W]::IsWindowVisible($A2)) "not hidden"
    N0 win toggle-hide ncmd-test-C | Out-Null; Assert ([W]::IsWindowVisible($A2)) "not shown again"
    N0 win client-size ncmd-test-C 420 260 | Out-Null; Assert ([W]::Client($A2) -eq '420x260') "client $([W]::Client($A2))"
    $len = N0 win send-msg ncmd-test-C 0x000E      # WM_GETTEXTLENGTH
    Assert ($len -eq '11') "WM_GETTEXTLENGTH = $len"
    N0 win post-msg ncmd-test-C close | Out-Null
    WaitFor { -not [W]::IsWindow($A2) } 5000
}
Check 'cdrom open/close' {
    $d = (Get-CimInstance Win32_CDROMDrive | Select -First 1).Drive
    if (-not $d) { return 'SKIP no optical drive' }
    N0 cdrom open | Out-Null; N0 cdrom close $d | Out-Null
    N cdrom open Q | Out-Null; ($global:rc -ne 0) -and ($global:err -match 'not an optical drive')
}
Check 'screensaver settings' {
    $before = J screensaver --status
    N0 screensaver --timeout 900 | Out-Null
    $now = J screensaver --status
    N0 screensaver --timeout $before.timeout_s | Out-Null
    Assert ($now.timeout_s -eq 900) "timeout $($now.timeout_s)"
    # the test VM disables the screensaver by Group Policy: switching it on must explain that
    N screensaver --on | Out-Null
    ($global:rc -eq 0) -or ($global:err -match 'Group Policy')
}
Check 'shell: PowerShell fallback + exit code + UTF-8' {
    $o = N shell 'Write-Output "héllo ✓"; exit 3'
    Assert ($global:rc -eq 3) "exit $global:rc"
    Assert ($o -eq 'héllo ✓') "output [$o]"
    # pwsh isn't installed in the VM: expect the 5.1 fallback warning
    if (Get-Command pwsh -ErrorAction SilentlyContinue) { $true } else { $global:err -match 'Windows PowerShell 5.1' }
}
Check 'shell: --using cmd, multi-line script, set-default' {
    $o = N shell --using cmd 'echo hi & exit /b 4'; Assert ($global:rc -eq 4 -and $o -eq 'hi') "cmd: $o / $global:rc"
    Set-Content "$tmp\script.ps1" "`$a = 20`n`$b = 22`nWrite-Output (`$a + `$b)"
    $o = (Get-Content "$tmp\script.ps1" -Raw) | & $Exe shell --using powershell -; Assert ("$o".Trim() -eq '42') "script: $o"
    N0 shell --set-default cmd | Out-Null
    $o = N shell 'echo %OS%'; $ok = $o -eq 'Windows_NT'
    N0 shell --set-default pwsh | Out-Null
    $ok
}

Write-Output ""
Write-Output ("{0} passed, {1} failed, {2} skipped" -f $script:pass, $script:fail, $script:skip)
if ($script:fail) { Write-Output ("failed: " + ($script:failed -join ', ')) }
exit $script:fail
