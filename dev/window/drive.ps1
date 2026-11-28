param(
    # Archive directory to open. Use a scratch archive, never real mail.
    [Parameter(Mandatory)] [string]$Archive,
    # Steps separated by ';'. Coordinates are CLIENT coordinates:
    #   click:x,y   dclick:x,y   context:x,y (right click)   move:x,y
    #   wheel:x,y,delta (120 = one notch up)
    #   key:VK      keyn:VKxN    (VK in hex: 0D Enter, 1B Esc, 09 Tab, 08 Backspace)
    #   text:abc    wait:ms      shot:file.png    close (as the X button)
    # Steps that use the REAL pointer and keyboard (the window is brought to
    # the front first; nobody should be using the computer meanwhile):
    #   rclick:x,y  rdrag:x1,y1,x2,y2  chord:ctrl+a (ctrl, shift, alt + key or VK hex)
    [string]$Steps = "",
    # Pause between steps, in milliseconds.
    [int]$Gap = 150,
    [string]$Exe = "$PSScriptRoot\..\..\target\debug\imapbro-app.exe",
    # Extra command-line arguments for the app.
    [string[]]$Extra = @(),
    # A file to write what the app prints to standard error into, to see why
    # it stopped.
    [string]$ErrorLog = ""
)
# Starts the app, drives its window with posted messages and captures it with
# PrintWindow, then closes it. Nothing here moves the real pointer, takes the
# focus or captures anything but the app's own window.
#
# Posted messages cannot carry modifier keys (GPUI reads them from the keyboard
# state) or drags; the r* steps and `chord` use the real pointer and keyboard
# for those. A real pointer resting over the window sends its own moves, so the
# script parks it in a corner of the screen first. Run with `pwsh`.
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class AppWindow {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
}
"@
# Without this, Windows reports scaled-down window sizes at 125/150 % and the
# capture is cropped. -4 = PER_MONITOR_AWARE_V2.
[AppWindow]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null

$start = @{ FilePath = $Exe; ArgumentList = (@("`"$Archive`"") + $Extra); PassThru = $true }
if ($ErrorLog) { $start.RedirectStandardError = $ErrorLog }
$process = Start-Process @start
try {
    $h = [IntPtr]::Zero
    for ($i = 0; $i -lt 80 -and $h -eq [IntPtr]::Zero; $i++) {
        Start-Sleep -Milliseconds 250
        $process.Refresh()
        if ($process.HasExited) { throw "the app exited with code $($process.ExitCode)" }
        $h = $process.MainWindowHandle
    }
    if ($h -eq [IntPtr]::Zero) { throw "no window appeared" }
    Start-Sleep -Milliseconds 1500

    function Pack([int]$x, [int]$y) { [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)) }
    function Key([int]$vk) {
        [AppWindow]::PostMessage($h, 0x100, [IntPtr]$vk, [IntPtr]1) | Out-Null
        Start-Sleep -Milliseconds 15
        [AppWindow]::PostMessage($h, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001) | Out-Null
    }
    function Click([int]$x, [int]$y) {
        [AppWindow]::PostMessage($h, 0x200, [IntPtr]0, (Pack $x $y)) | Out-Null
        Start-Sleep -Milliseconds 30
        [AppWindow]::PostMessage($h, 0x201, [IntPtr]1, (Pack $x $y)) | Out-Null
        [AppWindow]::PostMessage($h, 0x202, [IntPtr]0, (Pack $x $y)) | Out-Null
    }
    # Moves the real pointer to a client position of the app's window.
    function RealMove([int]$x, [int]$y) {
        $pt = New-Object AppWindow+POINT; $pt.X = $x; $pt.Y = $y
        [AppWindow]::ClientToScreen($h, [ref]$pt) | Out-Null
        [AppWindow]::SetCursorPos($pt.X, $pt.Y) | Out-Null
        Start-Sleep -Milliseconds 40
    }
    function RealButton([bool]$down) {
        [AppWindow]::mouse_event($(if ($down) { 0x2 } else { 0x4 }), 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 40
    }
    # Keep the real pointer away from the window unless a step puts it there.
    [AppWindow]::SetCursorPos(0, 0) | Out-Null

    function Shot([string]$path) {
        Start-Sleep -Milliseconds 400
        $r = New-Object AppWindow+RECT; [AppWindow]::GetWindowRect($h, [ref]$r) | Out-Null
        $bitmap = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap); $hdc = $graphics.GetHdc()
        # 2 = PW_RENDERFULLCONTENT, needed because GPUI draws through DirectX.
        [AppWindow]::PrintWindow($h, $hdc, 2) | Out-Null; $graphics.ReleaseHdc($hdc)
        $bitmap.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
        # Where the client area starts inside the capture: client = capture - offset.
        $pt = New-Object AppWindow+POINT; [AppWindow]::ClientToScreen($h, [ref]$pt) | Out-Null
        "shot: $path (client area starts at x=$($pt.X - $r.L), y=$($pt.Y - $r.T))"
    }

    foreach ($step in ($Steps.Split(';') | Where-Object { $_ -ne "" })) {
        $kind, $arg = $step.Split(':', 2)
        switch ($kind) {
            "click" { $x, $y = $arg.Split(','); Click $x $y }
            "dclick" {
                $x, $y = $arg.Split(','); Click $x $y; Start-Sleep -Milliseconds 40
                [AppWindow]::PostMessage($h, 0x203, [IntPtr]1, (Pack $x $y)) | Out-Null
                [AppWindow]::PostMessage($h, 0x202, [IntPtr]0, (Pack $x $y)) | Out-Null
            }
            "context" {
                # A right click, as posted messages.
                $x, $y = $arg.Split(',')
                [AppWindow]::PostMessage($h, 0x200, [IntPtr]0, (Pack $x $y)) | Out-Null
                Start-Sleep -Milliseconds 30
                [AppWindow]::PostMessage($h, 0x204, [IntPtr]2, (Pack $x $y)) | Out-Null
                [AppWindow]::PostMessage($h, 0x205, [IntPtr]0, (Pack $x $y)) | Out-Null
            }
            "move" { $x, $y = $arg.Split(','); [AppWindow]::PostMessage($h, 0x200, [IntPtr]0, (Pack $x $y)) | Out-Null }
            "wheel" {
                # WM_MOUSEWHEEL carries SCREEN coordinates.
                $x, $y, $d = $arg.Split(',')
                $pt = New-Object AppWindow+POINT; $pt.X = [int]$x; $pt.Y = [int]$y
                [AppWindow]::ClientToScreen($h, [ref]$pt) | Out-Null
                [AppWindow]::PostMessage($h, 0x20A, [IntPtr]([int]$d -shl 16), (Pack $pt.X $pt.Y)) | Out-Null
            }
            "key" { Key ([Convert]::ToInt32($arg, 16)) }
            "keyn" {
                $vk, $n = $arg.Split('x')
                for ($i = 0; $i -lt [int]$n; $i++) { Key ([Convert]::ToInt32($vk, 16)); Start-Sleep -Milliseconds 20 }
            }
            "text" {
                foreach ($c in $arg.ToCharArray()) {
                    [AppWindow]::PostMessage($h, 0x102, [IntPtr][int]$c, [IntPtr]1) | Out-Null
                    Start-Sleep -Milliseconds 20
                }
            }
            "rclick" {
                [AppWindow]::SetForegroundWindow($h) | Out-Null
                $x, $y = $arg.Split(','); RealMove $x $y; RealButton $true; RealButton $false
                [AppWindow]::SetCursorPos(0, 0) | Out-Null
            }
            "rdrag" {
                [AppWindow]::SetForegroundWindow($h) | Out-Null
                $x1, $y1, $x2, $y2 = $arg.Split(',')
                RealMove $x1 $y1; RealButton $true
                for ($i = 1; $i -le 12; $i++) {
                    RealMove ([int]$x1 + ([int]$x2 - [int]$x1) * $i / 12) ([int]$y1 + ([int]$y2 - [int]$y1) * $i / 12)
                }
                RealButton $false
                [AppWindow]::SetCursorPos(0, 0) | Out-Null
            }
            "chord" {
                [AppWindow]::SetForegroundWindow($h) | Out-Null
                $names = @{ ctrl = 0x11; shift = 0x10; alt = 0x12; enter = 0x0D; esc = 0x1B; tab = 0x09; del = 0x2E }
                $codes = foreach ($part in $arg.ToLower().Split('+')) {
                    if ($names.ContainsKey($part)) { $names[$part] }
                    elseif ($part.Length -eq 1) { [int][char]$part.ToUpper() }
                    else { [Convert]::ToInt32($part, 16) }
                }
                foreach ($code in $codes) { [AppWindow]::keybd_event([byte]$code, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 20 }
                [array]::Reverse($codes)
                foreach ($code in $codes) { [AppWindow]::keybd_event([byte]$code, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 20 }
            }
            "close" {
                # Asks the window to close, as a click on its X does, and waits.
                [AppWindow]::PostMessage($h, 0x0010, [IntPtr]0, [IntPtr]0) | Out-Null
                [void]$process.WaitForExit(5000)
            }
            "wait" { Start-Sleep -Milliseconds ([int]$arg) }
            "shot" { Shot $arg }
            default { throw "unknown step: $step" }
        }
        Start-Sleep -Milliseconds $Gap
    }
} finally {
    if (-not $process.HasExited) { $process.Kill() }
}
