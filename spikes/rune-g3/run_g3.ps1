# Launch an exe with the given env, pin its window topmost (no focus needed), optionally capture
# the window contents (PrintWindow, full-content flag) and/or wait for it to exit; print stderr.
param([string]$Exe, [string]$EnvPairs = "", [string]$Snap = "", [int]$Wait = 5, [switch]$WaitExit, [switch]$NoTop)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class W2 {
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint f);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  public struct RECT { public int L, T, R, B; }
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  // The process's largest visible top-level window (skips hidden helper windows).
  public static IntPtr Biggest(uint pid) {
    IntPtr best = IntPtr.Zero; long area = 0;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && IsWindowVisible(h)) {
        RECT r; GetWindowRect(h, out r);
        long a = (long)(r.R - r.L) * (r.B - r.T);
        if (a > area) { area = a; best = h; }
      }
      return true;
    }, IntPtr.Zero);
    return best;
  }
}
"@
[W2]::SetProcessDPIAware() | Out-Null
foreach ($kv in $EnvPairs.Split(";")) { if ($kv) { $k, $v = $kv.Split("=", 2); Set-Item -Path "env:$k" -Value $v } }
$err = [System.IO.Path]::GetTempFileName()
$p = Start-Process -FilePath $Exe -PassThru -RedirectStandardError $err
$h = [IntPtr]::Zero
Start-Sleep -Seconds 2
for ($i = 0; $i -lt 100 -and $h -eq [IntPtr]::Zero; $i++) { Start-Sleep -Milliseconds 100; $h = [W2]::Biggest([uint32]$p.Id) }
function Show-Rect($tag) { $q = New-Object W2+RECT; [W2]::GetWindowRect($h, [ref]$q) | Out-Null; "$tag rect $($q.L),$($q.T) $($q.R-$q.L)x$($q.B-$q.T) iconic=$([W2]::IsIconic($h))" }
Show-Rect "found"
$wasMin = [W2]::IsIconic($h)
[W2]::ShowWindow($h, 4) | Out-Null   # SW_SHOWNOACTIVATE: something on this desktop minimizes new windows
if (-not $NoTop) { [W2]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, 0x0013) | Out-Null }   # HWND_TOPMOST, NOSIZE|NOMOVE|NOACTIVATE
Show-Rect "after restore+topmost"
if ($Snap) {
  Start-Sleep -Milliseconds 450
  $r = New-Object W2+RECT; [W2]::GetWindowRect($h, [ref]$r) | Out-Null
  $bmp = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
  # Keep the capture only if it is really our window: the controls panel background must be
  # the app's #1e1e1e at several points (otherwise another window was on top: discard).
  $ok = 0
  "rect $($r.L),$($r.T) $($bmp.Width)x$($bmp.Height)"
  if ($bmp.Height -lt 800) { "discarded: unexpected window size"; Stop-Process -Id $p.Id -Force; return }
  foreach ($y in 300, 500, 700) { $c = $bmp.GetPixel(30, $y); if ($c.R -eq 0x1e -and $c.G -eq 0x1e -and $c.B -eq 0x1e) { $ok++ } }
  if ($ok -ge 2) { $crop = $bmp.Clone((New-Object System.Drawing.Rectangle 8, 0, ($bmp.Width - 16), ($bmp.Height - 8)), $bmp.PixelFormat); $crop.Save($Snap, [System.Drawing.Imaging.ImageFormat]::Png); "saved" } else { "discarded: window not on top ($ok/3 checks)" }
  Stop-Process -Id $p.Id -Force
} elseif ($WaitExit) {
  $restores = 0
  while (-not $p.HasExited) {
    if ([W2]::IsIconic($h)) { [W2]::ShowWindow($h, 4) | Out-Null; $restores++ }
    Start-Sleep -Milliseconds 100
  }
  "window re-restored $restores times"
}
Get-Content $err | Where-Object { $_ -match "frames=|mean|memory|first|\[g3|GPU setup|upload|refused|rune:" }
Start-Sleep -Milliseconds 300; Remove-Item $err -ErrorAction SilentlyContinue
