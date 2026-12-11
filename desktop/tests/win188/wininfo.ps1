param([string]$Action = 'info')
# win188 自测用：在桌面会话里找 PP远程 Rust 主窗口，info / restore（移到 300,300），输出 JSON 到 Downloads\wininfo.json
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class W {
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L,T,R,B; }
 public delegate bool EnumProc(IntPtr h, IntPtr l);
 [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
 [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
 [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int cx, int cy, uint f);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
 [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
 [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
}
'@
if ($Action -eq 'all') {
  # 调试用：列出 PPDeskRS / ppdesk 进程的所有顶层窗口（类名、标题、可见性、rect）
  [W]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
  $pids = @((Get-Process PPDeskRS,ppdesk,ppdesk-new -EA SilentlyContinue).Id)
  $list = @()
  $cb = [W+EnumProc]{ param($h, $l)
    $p = 0; [W]::GetWindowThreadProcessId($h, [ref]$p) | Out-Null
    if ($pids -contains $p) { $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
      $c = New-Object Text.StringBuilder 256; [W]::GetClassName($h, $c, 256) | Out-Null
      $t = New-Object Text.StringBuilder 256; [W]::GetWindowText($h, $t, 256) | Out-Null
      $script:list += [pscustomobject]@{ pid=$p; vis=[W]::IsWindowVisible($h); rect=@($r.L,$r.T,$r.R,$r.B); cls=$c.ToString(); title=$t.ToString() } }
    return $true }
  [W]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  @{ windows = $list } | ConvertTo-Json -Compress -Depth 3 | Out-File C:\Users\Administrator\Downloads\wininfo.json -Encoding ascii
  exit
}
if ($Action -eq 'ov') {
  # 找被控端悬浮条窗口（小标签约 96×22，展开后约 500×42）：返回 rect 和可见性
  [W]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
  $pids = @((Get-Process PPDeskRS,ppdesk -EA SilentlyContinue).Id)
  $sb = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $o = @{ found = $false; screen = @($sb.Left, $sb.Top, $sb.Width, $sb.Height) }
  $cb = [W+EnumProc]{ param($h, $l)
    $p = 0; [W]::GetWindowThreadProcessId($h, [ref]$p) | Out-Null
    if ($pids -contains $p) { $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
      $c = New-Object Text.StringBuilder 256; [W]::GetClassName($h, $c, 256) | Out-Null
      $t = New-Object Text.StringBuilder 256; [W]::GetWindowText($h, $t, 256) | Out-Null
      $w = $r.R - $r.L; $h2 = $r.B - $r.T
      if ($c.ToString() -eq 'Tauri Window' -and $t.ToString() -like 'PP*Rust' -and $w -lt 900 -and $h2 -lt 90 -and $w -gt 40) { $script:o = @{ found = $true; rect = @($r.L, $r.T, $r.R, $r.B); visible = -not [W]::IsIconic($h) } } }
    return $true }
  [W]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  $o | ConvertTo-Json -Compress | Out-File C:\Users\Administrator\Downloads\wininfo.json -Encoding ascii
  exit
}
if ($Action -eq 'shot') {
  # 截整个桌面（含悬浮条、任务栏）到 Downloads\wininfo.png，远程看被控端真实画面用
  Add-Type -AssemblyName System.Drawing, System.Windows.Forms
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
  $g = [Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
  $g.Dispose()
  $bmp.Save('C:\Users\Administrator\Downloads\wininfo.png', [Drawing.Imaging.ImageFormat]::Png)
  $bmp.Dispose()
  Set-Content C:\Users\Administrator\Downloads\wininfo.json -Encoding ascii -Value '{"shot":true}'
  exit
}
if ($Action -like 'clip-*') {
  # 剪贴板测试：clip-info 读当前剪贴板；clip-setimg 放一张 320x200 的图；clip-setfiles 放两个测试文件
  Add-Type -AssemblyName System.Windows.Forms, System.Drawing
  $o = @{}
  if ($Action -eq 'clip-setimg') {
    $b = New-Object Drawing.Bitmap 320, 200; $g = [Drawing.Graphics]::FromImage($b); $g.Clear([Drawing.Color]::FromArgb(255, 30, 144, 255)); $g.Dispose()
    [Windows.Forms.Clipboard]::SetImage($b)
  } elseif ($Action -eq 'clip-setfiles') {
    $d = 'C:\Users\Administrator\Downloads\cliptest'; New-Item -ItemType Directory -Force $d | Out-Null
    Set-Content "$d\win-a.txt" 'hello from win188' -Encoding ascii; [IO.File]::WriteAllBytes("$d\win-b.bin", [byte[]](1..200))
    $c = New-Object Collections.Specialized.StringCollection; $c.Add("$d\win-a.txt") | Out-Null; $c.Add("$d\win-b.bin") | Out-Null
    [Windows.Forms.Clipboard]::SetFileDropList($c)
  }
  if ([Windows.Forms.Clipboard]::ContainsImage()) { $i = [Windows.Forms.Clipboard]::GetImage(); $o.image = @($i.Width, $i.Height) }
  if ([Windows.Forms.Clipboard]::ContainsFileDropList()) {
    $o.files = @([Windows.Forms.Clipboard]::GetFileDropList() | % { @{ path = $_; size = (Get-Item $_ -EA SilentlyContinue).Length } })
  }
  if ([Windows.Forms.Clipboard]::ContainsText()) { $t = [Windows.Forms.Clipboard]::GetText(); $o.text = $t.Substring(0, [Math]::Min(80, $t.Length)) }
  $o | ConvertTo-Json -Compress -Depth 4 | Out-File C:\Users\Administrator\Downloads\wininfo.json -Encoding ascii
  exit
}
[W]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
$pids = @((Get-Process PPDeskRS -EA SilentlyContinue).Id)
$best = [IntPtr]::Zero
$cb = [W+EnumProc]{ param($h, $l)
  $p = 0; [W]::GetWindowThreadProcessId($h, [ref]$p) | Out-Null
  if ($pids -contains $p) { $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
    $c = New-Object Text.StringBuilder 256; [W]::GetClassName($h, $c, 256) | Out-Null
    $t = New-Object Text.StringBuilder 256; [W]::GetWindowText($h, $t, 256) | Out-Null
    if ($c.ToString() -eq 'Tauri Window' -and $t.ToString() -like 'PP*Rust' -and (($r.R - $r.L) -gt 300 -or [W]::IsIconic($h))) { $script:best = $h } }
  return $true }
[W]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
$h = $script:best
$o = @{ hwnd = [int64]$h }
if ($Action -eq 'restore') { [W]::ShowWindow($h, 9) | Out-Null; Start-Sleep -m 300; [W]::SetWindowPos($h, [IntPtr]::Zero, 300, 300, 0, 0, 0x15) | Out-Null; Start-Sleep -m 300 }
$r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
$o.rect = @($r.L, $r.T, $r.R, $r.B); $o.iconic = [W]::IsIconic($h)
if (-not $o.iconic) {
  $y = $r.T + 15
  $o.dpi = [W]::GetDpiForWindow($h)
  # Win11 标准布局：窗口矩形左右各有 8px 看不见的边框，标题栏按钮每个 46px（按 DPI 缩放），最小化是从右数第三个
  $s = $o.dpi / 96.0; $vr = $r.R - [int](8 * $s)
  $o.min = @([int]($vr - 46 * $s * 2.5), $y)
  $o.caption = @([int]($r.L + 200), $y)
}
$o | ConvertTo-Json -Compress | Out-File C:\Users\Administrator\Downloads\wininfo.json -Encoding ascii
