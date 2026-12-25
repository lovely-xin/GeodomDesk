param(
    [Parameter(Mandatory=$true)][string]$Client,
    [Parameter(Mandatory=$true)][ValidateSet('default','software','fallback','legacy')][string]$Renderer
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true') { throw 'Run the window test on a disposable Windows runner.' }

Add-Type -AssemblyName System.Drawing
if (-not ('MainWindowRedraw' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MainWindowRedraw {
    [StructLayout(LayoutKind.Sequential)]
    private struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32", CharSet=CharSet.Unicode)]
    private static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32")] public static extern bool ShowWindow(IntPtr window, int command);
    [DllImport("user32")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] private static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32")] private static extern bool SetWindowPos(IntPtr window, IntPtr after,
        int x, int y, int width, int height, uint flags);
    [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32", CharSet=CharSet.Unicode)]
    private static extern IntPtr GetProp(IntPtr window, string property);
    [DllImport("user32")] private static extern bool GetWindowRect(IntPtr window, out Rect rect);
    public static int Presentation(IntPtr child) {
        return GetProp(child, "GeodomDesk.Presentation").ToInt32();
    }
    public static bool SoftwareFrames(IntPtr child) {
        return GetProp(child, "GeodomDesk.SoftwareFrames") != IntPtr.Zero;
    }

    // DirectComposition surfaces may be absent from PrintWindow's GDI copy.
    // Sample only visible points belonging to this runner's Flutter client.
    [DllImport("user32")] private static extern IntPtr GetDC(IntPtr window);
    [DllImport("user32")] private static extern int ReleaseDC(IntPtr window, IntPtr dc);
    [DllImport("gdi32")] private static extern uint GetPixel(IntPtr dc, int x, int y);
    [DllImport("gdi32")] private static extern bool PtVisible(IntPtr dc, int x, int y);
    public static bool HasComposedPixels(IntPtr window) {
        var child = Surface(window);
        if (child == IntPtr.Zero || !Fits(window, child)) return false;
        var size = Extent(child);
        var dc = GetDC(child);
        if (dc == IntPtr.Zero) return false;
        try {
            var colors = new System.Collections.Generic.HashSet<uint>();
            for (int y=45; y < size[1]-6; y+=Math.Max(1, size[1]/34)) {
                for (int x=8; x < size[0]-8; x+=Math.Max(1, size[0]/48)) {
                    if (!PtVisible(dc, x, y)) continue;
                    var color = GetPixel(dc, x, y);
                    if (color != 0xffffffff) colors.Add(color);
                    if (colors.Count >= 6) return true;
                }
            }
            return false;
        } finally { ReleaseDC(child, dc); }
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct Point { public int X, Y; }
    [DllImport("user32")] private static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32")] private static extern IntPtr WindowFromPoint(Point point);
    [DllImport("gdi32")] private static extern IntPtr CreateCompatibleDC(IntPtr dc);
    [DllImport("gdi32")] private static extern IntPtr CreateCompatibleBitmap(IntPtr dc, int w, int h);
    [DllImport("gdi32")] private static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);
    [DllImport("gdi32")] private static extern bool DeleteObject(IntPtr obj);
    [DllImport("gdi32")] private static extern bool DeleteDC(IntPtr dc);
    [DllImport("gdi32")] private static extern bool BitBlt(IntPtr dst, int dx, int dy, int w, int h,
        IntPtr src, int sx, int sy, uint rop);
    [DllImport("dwmapi")] private static extern int DwmFlush();
    [DllImport("user32")] public static extern bool IsZoomed(IntPtr window);
    public static bool Recreated(IntPtr child) {
        return GetProp(child, "GeodomDesk.SurfaceRecreated") != IntPtr.Zero;
    }

    // Sample only the Flutter child, on a separate thread while synchronous
    // WM_SIZE is in flight. A settled-window snapshot alone misses a flash.
    public sealed class ResizeProbe : IDisposable {
        private readonly IntPtr child;
        private readonly System.Threading.Thread thread;
        private volatile bool stop;
        public int White, Content, Samples;
        public ResizeProbe(IntPtr view) {
            child = view;
            thread = new System.Threading.Thread(Observe);
            thread.IsBackground = true;
            thread.Start();
        }
        private void Observe() {
            var previous = SetThreadDpiAwarenessContext(new IntPtr(-4));
            var dc = GetDC(IntPtr.Zero);
            var memory = CreateCompatibleDC(dc);
            var bitmap = CreateCompatibleBitmap(dc, 281, 201);
            var saved = SelectObject(memory, bitmap);
            try {
                if (dc == IntPtr.Zero || memory == IntPtr.Zero || bitmap == IntPtr.Zero ||
                    saved == IntPtr.Zero) return;
                while (!stop) {
                    if (DwmFlush() != 0) System.Threading.Thread.Sleep(16);
                    else System.Threading.Thread.Sleep(1);
                    if (!IsWindowVisible(child)) continue;
                    var extent = Extent(child);
                    if (extent[0] < 300 || extent[1] < 220) continue;
                    // The child DC can expose only the white GDI backing store.
                    // Read the composed result at visible client points on the
                    // disposable runner. Never store or export a screenshot.
                    var origin = new Point();
                    if (!ClientToScreen(child, ref origin)) continue;
                    // One small readback per refresh avoids mixing different frames.
                    if (!BitBlt(memory, 0, 0, 281, 201, dc, origin.X, origin.Y, 0x00CC0020)) continue;
                    int valid = 0, white = 0, colored = 0;
                    // Fixed points stay in the overlap of old and new sizes.
                    foreach (int x in new int[] { 20, 60, 110, 150, 240, 280 }) {
                        foreach (int y in new int[] { 50, 92, 143, 200 }) {
                            var pt = new Point { X = origin.X+x, Y = origin.Y+y };
                            if (WindowFromPoint(pt) != child) continue;
                            uint c = GetPixel(memory, x, y);
                            if (c == 0xffffffff) continue;
                            valid++;
                            if (c == 0x00ffffff) white++;
                            else if (c != 0) colored++;
                        }
                    }
                    if (valid >= 18) {
                        Samples++;
                        if (white == valid) White++;
                        if (colored >= 3) Content++;
                    }
                }
            } finally {
                if (saved != IntPtr.Zero) SelectObject(memory, saved);
                if (bitmap != IntPtr.Zero) DeleteObject(bitmap);
                if (memory != IntPtr.Zero) DeleteDC(memory);
                if (dc != IntPtr.Zero) ReleaseDC(IntPtr.Zero, dc);
                SetThreadDpiAwarenessContext(previous);
            }
        }
        public void Dispose() {
            stop = true;
            if (!thread.Join(3000)) throw new TimeoutException("Resize probe did not stop");
        }
    }
    public static void Resize(IntPtr window, int dx, int dy) {
        Rect r;
        if (!GetWindowRect(window, out r) ||
            !SetWindowPos(window, IntPtr.Zero, 0, 0, r.Right-r.Left+dx, r.Bottom-r.Top+dy, 0x16))
            throw new InvalidOperationException("Cannot resize the application window");
    }
    public static int[] Extent(IntPtr window) {
        Rect r;
        if (!GetClientRect(window, out r)) return new int[] {0, 0};
        return new int[] {r.Right, r.Bottom};
    }
    public static string Describe(IntPtr window) {
        Rect r;
        return GetClientRect(window, out r)
             ? String.Format("{0}x{1} visible={2}", r.Right, r.Bottom, IsWindowVisible(window))
             : "missing";
    }
    public static IntPtr Surface(IntPtr window) { return FindWindowEx(window, IntPtr.Zero, "FLUTTERVIEW", null); }
    public static IntPtr OwnedWindow(uint pid, string title) {
        var window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, "GEODOMDESK_RUNNER_WIN32_WINDOW", title)) != IntPtr.Zero) {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner == pid) return window;
        }
        return IntPtr.Zero;
    }
    public static IntPtr NewSessionWindow(uint pid, System.Collections.Generic.HashSet<IntPtr> seen) {
        var window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, "RustdeskMultiWindow", null)) != IntPtr.Zero) {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner == pid && !seen.Contains(window) && IsWindowVisible(window)) return window;
        }
        return IntPtr.Zero;
    }
    public static void HideSurface(IntPtr child) {
        ShowWindow(child, 0);
        if (!SetWindowPos(child, IntPtr.Zero, 0, 0, 0, 0, 0x16))
            throw new InvalidOperationException("Could not collapse the Flutter surface");
    }
    public static bool Fits(IntPtr parent, IntPtr child) {
        Rect p, c;
        return IsWindowVisible(child) && GetClientRect(parent, out p) && GetClientRect(child, out c)
            && p.Right > 0 && p.Bottom > 0 && p.Right == c.Right && p.Bottom == c.Bottom;
    }
}
'@
}
function Wait-For([scriptblock]$Check, [string]$Failure) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Check) { return }
        Start-Sleep -Milliseconds 150
    } while ($timer.Elapsed.TotalSeconds -lt 15)
    throw "$Failure Main $([MainWindowRedraw]::Describe($mainWindow)), Flutter $([MainWindowRedraw]::Describe($surface)), process exited=$($process.HasExited)."
}

function Test-WindowPixels([IntPtr]$Window) {
    $size = [MainWindowRedraw]::Extent($Window)
    if ($size[0] -lt 80 -or $size[1] -lt 80) { return $false }
    $bitmap = [Drawing.Bitmap]::new($size[0], $size[1])
    try {
        $g = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $dc = $g.GetHdc()
            try { $painted = [MainWindowRedraw]::PrintWindow($Window, $dc, 3) }
            finally { $g.ReleaseHdc($dc) }
        } finally { $g.Dispose() }
        if (!$painted) { return [MainWindowRedraw]::HasComposedPixels($Window) }
        $colors = [Collections.Generic.HashSet[int]]::new()
        for ($y = 42; $y -lt $size[1]-6; $y += [Math]::Max(1,[int]($size[1]/34))) {
            for ($x = 8; $x -lt $size[0]-8; $x += [Math]::Max(1,[int]($size[0]/48))) {
                $null = $colors.Add($bitmap.GetPixel($x,$y).ToArgb())
                if ($colors.Count -ge 6) { return $true }
            }
        }
        return [MainWindowRedraw]::HasComposedPixels($Window)
    } finally { $bitmap.Dispose() }
}
function Assert-Presentation([IntPtr]$Child, [string]$Role) {
    $actual = [MainWindowRedraw]::Presentation($Child)
    $expected = if ($Renderer -eq 'legacy') { 0 } elseif ($Renderer -eq 'default') { 1 } else { 2 }
    if ($actual -ne $expected) { throw "$Role requested $Renderer but selected presentation $actual." }
    $softwareFrames = [MainWindowRedraw]::SoftwareFrames($Child)
    if ($softwareFrames -ne ($actual -eq 2)) { throw "$Role video delivery does not match its compositor." }
    Write-Output "$Role requested $Renderer, actual=$actual, software frames=$softwareFrames."
}

function Test-SessionWindows($StartInfo, $Owner) {
    $seen = [Collections.Generic.HashSet[IntPtr]]::new()
    # Reserve a loopback port without listening; no device can accept this connection.
    $socket = [Net.Sockets.Socket]::new([Net.Sockets.AddressFamily]::InterNetwork,
        [Net.Sockets.SocketType]::Stream, [Net.Sockets.ProtocolType]::Tcp)
    try {
        $socket.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0))
        foreach ($mode in 'file-transfer','terminal','port-forward','connect','view-camera') {
            $StartInfo.Arguments = "--$mode 127.0.0.1:$($socket.LocalEndPoint.Port)"
            $launcher = [Diagnostics.Process]::Start($StartInfo)
            try {
                Wait-For {
                    $hwnd = [MainWindowRedraw]::NewSessionWindow($Owner.Id, $seen)
                    $hwnd -ne [IntPtr]::Zero -and (Test-WindowPixels $hwnd)
                } "$mode did not open and paint its session window."
            } finally { $launcher.Dispose() }
            $tool = [MainWindowRedraw]::NewSessionWindow($Owner.Id, $seen)
            $null = $seen.Add($tool)
            $child = [MainWindowRedraw]::Surface($tool)
            Wait-For { [MainWindowRedraw]::Fits($tool, $child) } "$mode did not size its Flutter view."
            Assert-Presentation $child $mode
            $null = [MainWindowRedraw]::ShowWindow($tool, 0)
            [MainWindowRedraw]::HideSurface($child)
            $null = [MainWindowRedraw]::ShowWindow($tool, 4)
            Wait-For { [MainWindowRedraw]::Fits($tool, $child) } "$mode did not restore its Flutter view size."
            Wait-For { Test-WindowPixels $tool } "$mode did not repaint its restored view."
            Write-Output "$mode restored its view and content."
        }
    } finally {
        $socket.Dispose()
        $StartInfo.Arguments = ''
    }
}

$mainWindow = [IntPtr]::Zero
$surface = [IntPtr]::Zero
$start = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Client).Path)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
# Default must work without any user setup. Simulate an unavailable ANGLE
# platform only inside the fallback child process.
$start.EnvironmentVariables.Remove('ANGLE_DEFAULT_PLATFORM')
$start.EnvironmentVariables.Remove('GEODOMDESK_WINDOW_RENDERER')
if ($Renderer -eq 'software') { $start.EnvironmentVariables['GEODOMDESK_WINDOW_RENDERER'] = 'software' }
if ($Renderer -eq 'fallback') { $start.EnvironmentVariables['ANGLE_DEFAULT_PLATFORM'] = 'swiftshader' }
$oldDpi = [MainWindowRedraw]::SetThreadDpiAwarenessContext([IntPtr](-4))
try {
    foreach ($role in 'Home', 'Installer', 'ConnectionManager') {
        $title = 'GeodomDesk'
        $start.Arguments = ''
        if ($role -eq 'Installer') {
            $title = 'GeodomDesk - Install'
            $start.Arguments = '--install'
        } elseif ($role -eq 'ConnectionManager') {
            $title = 'GeodomDesk - Connection Manager'
            $start.Arguments = '--cm'
        }
        $mainWindow = [IntPtr]::Zero
        $surface = [IntPtr]::Zero
        $process = [Diagnostics.Process]::Start($start)
        try {
            Wait-For {
                $script:mainWindow = [MainWindowRedraw]::OwnedWindow($process.Id, $title)
                if ($mainWindow -eq [IntPtr]::Zero) { return $false }
                $script:surface = [MainWindowRedraw]::Surface($mainWindow)
                if ($role -eq 'ConnectionManager') {
                    return $surface -ne [IntPtr]::Zero -and
                        ($Renderer -eq 'legacy' -or [MainWindowRedraw]::Presentation($surface) -ne 0)
                }
                $surface -ne [IntPtr]::Zero -and [MainWindowRedraw]::Fits($mainWindow, $surface)
            } "$role did not show its Flutter view on startup."
            Assert-Presentation $surface $role
            # Without an active incoming connection, the manager stays hidden.
            if ($role -eq 'ConnectionManager') { continue }
            Wait-For { Test-WindowPixels $mainWindow } "$role did not paint its content."
            if ($role -eq 'Home') {
                $original = [MainWindowRedraw]::Extent($mainWindow)
                foreach ($delta in 1, -1) {
                    [MainWindowRedraw]::Resize($mainWindow, (73*$delta), (31*$delta))
                    $factor = if ($delta -gt 0) { 1 } else { 0 }
                    Wait-For {
                        $size = [MainWindowRedraw]::Extent($mainWindow)
                        $size[0] -eq ($original[0]+73*$factor) -and $size[1] -eq ($original[1]+31*$factor) -and
                            [MainWindowRedraw]::Fits($mainWindow, $surface) -and (Test-WindowPixels $mainWindow)
                    } "$role did not repaint after an asymmetric resize."
                }
                $baseline = [MainWindowRedraw+ResizeProbe]::new($surface)
                try {
                    Wait-For { $baseline.Samples -ge 8 } 'Unable to sample the stationary client.'
                } finally { $baseline.Dispose() }
                Write-Output "Baseline $Renderer samples=$($baseline.Samples), content=$($baseline.Content), white=$($baseline.White)"
                if ($baseline.Content -lt 3 -or $baseline.White -gt 0) {
                    throw 'Could not establish a visible, non-blank baseline before resize.'
                }
                $probe = [MainWindowRedraw+ResizeProbe]::new($surface)
                try {
                    foreach ($iteration in 1..3) {
                        $null = [MainWindowRedraw]::ShowWindow($mainWindow, 3)
                        Wait-For {
                            [MainWindowRedraw]::IsZoomed($mainWindow) -and
                                [MainWindowRedraw]::Fits($mainWindow, $surface)
                        } 'Maximized window dimensions did not settle.'
                        $null = [MainWindowRedraw]::ShowWindow($mainWindow, 9)
                        Wait-For {
                            ![MainWindowRedraw]::IsZoomed($mainWindow) -and
                                [MainWindowRedraw]::Fits($mainWindow, $surface)
                        } 'Restored window dimensions did not settle.'
                    }
                    # Change only one dimension and immediately reverse it.
                    foreach ($step in 1..4) {
                        [MainWindowRedraw]::Resize($mainWindow, 37, 0)
                        [MainWindowRedraw]::Resize($mainWindow, -37, 0)
                        [MainWindowRedraw]::Resize($mainWindow, 0, 23)
                        [MainWindowRedraw]::Resize($mainWindow, 0, -23)
                    }
                    foreach ($step in 1, -1) {
                        foreach ($tick in 1..12) {
                            [MainWindowRedraw]::Resize($mainWindow, (7*$step), (3*$step))
                            Start-Sleep -Milliseconds 12
                        }
                    }
                    Wait-For {
                        $size = [MainWindowRedraw]::Extent($mainWindow)
                        $size[0] -eq $original[0] -and $size[1] -eq $original[1] -and
                            [MainWindowRedraw]::Fits($mainWindow, $surface) -and (Test-WindowPixels $mainWindow)
                    } 'Window size or content did not recover after continuous resize.'
                } finally { $probe.Dispose() }
                Write-Output "Resize $Renderer samples=$($probe.Samples), content=$($probe.Content), white=$($probe.White)"
                if ([MainWindowRedraw]::Recreated($surface)) {
                    throw 'Normal resize destroyed the DirectComposition surface.'
                }
                if ($probe.White -gt 0) { throw 'Blank white frame during resize.' }
                if ($probe.Content -lt 3) {
                    throw 'Too few visible samples to verify the resize transition.'
                }
            }
            # Let the startup watchdog expire so it cannot satisfy the reopen check.
            Start-Sleep -Seconds 8
            $null = [MainWindowRedraw]::ShowWindow($mainWindow, 0)
            [MainWindowRedraw]::HideSurface($surface)
            $null = [MainWindowRedraw]::ShowWindow($mainWindow, 4)
            Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } "$role stayed blank after showing its window."
            if ($role -eq 'Home') {
                [MainWindowRedraw]::HideSurface($surface)
                $launcher = [Diagnostics.Process]::Start($start)
                try {
                    Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'Reopening the visible home left a blank surface.'
                } finally { $launcher.Dispose() }
            }
            Wait-For { Test-WindowPixels $mainWindow } "$role recovered its size but did not repaint."
            if ($role -eq 'Home') { Test-SessionWindows $start $process }
            Write-Output "$role recovered its Flutter view and content."
        } finally {
            if (!$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
            $process.Dispose()
        }
    }
} finally {
    $null = [MainWindowRedraw]::SetThreadDpiAwarenessContext($oldDpi)
}
