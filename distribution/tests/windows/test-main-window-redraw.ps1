param([Parameter(Mandatory=$true)][string]$Client)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true') { throw 'Run the window test on a disposable Windows runner.' }

Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MainWindowRedraw {
    [StructLayout(LayoutKind.Sequential)]
    private struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32", CharSet=CharSet.Unicode)]
    public static extern IntPtr FindWindow(string cls, string title);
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
    public static IntPtr NewToolWindow(uint pid, System.Collections.Generic.HashSet<IntPtr> seen) {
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
        if (!$painted) { return $false }
        $colors = [Collections.Generic.HashSet[int]]::new()
        for ($y = 42; $y -lt $size[1]-6; $y += [Math]::Max(1,[int]($size[1]/34))) {
            for ($x = 8; $x -lt $size[0]-8; $x += [Math]::Max(1,[int]($size[0]/48))) {
                $null = $colors.Add($bitmap.GetPixel($x,$y).ToArgb())
                if ($colors.Count -ge 6) { return $true }
            }
        }
        return $false
    } finally { $bitmap.Dispose() }
}
function Test-ToolWindows($StartInfo, $Owner) {
    $seen = [Collections.Generic.HashSet[IntPtr]]::new()
    # Reserve a loopback port without listening; no device can accept this connection.
    $socket = [Net.Sockets.Socket]::new([Net.Sockets.AddressFamily]::InterNetwork,
        [Net.Sockets.SocketType]::Stream, [Net.Sockets.ProtocolType]::Tcp)
    try {
        $socket.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Loopback, 0))
        foreach ($mode in 'file-transfer','terminal','port-forward') {
            $StartInfo.Arguments = "--$mode 127.0.0.1:$($socket.LocalEndPoint.Port)"
            $launcher = [Diagnostics.Process]::Start($StartInfo)
            try {
                Wait-For {
                    $hwnd = [MainWindowRedraw]::NewToolWindow($Owner.Id, $seen)
                    $hwnd -ne [IntPtr]::Zero -and (Test-WindowPixels $hwnd)
                } "$mode did not open and paint its tool window."
            } finally { $launcher.Dispose() }
            $tool = [MainWindowRedraw]::NewToolWindow($Owner.Id, $seen)
            $null = $seen.Add($tool)
            $child = [MainWindowRedraw]::Surface($tool)
            Wait-For { [MainWindowRedraw]::Fits($tool, $child) } "$mode did not size its Flutter view."
            if ($mode -in 'terminal','port-forward') {
                # Simulate a view lost while hidden after the startup timer expires.
                Start-Sleep -Seconds 6
                $null = [MainWindowRedraw]::ShowWindow($tool, 0)
                [MainWindowRedraw]::HideSurface($child)
                $null = [MainWindowRedraw]::ShowWindow($tool, 4)
                Wait-For { [MainWindowRedraw]::Fits($tool, $child) } "$mode did not restore its Flutter view size."
                Wait-For { Test-WindowPixels $tool } "$mode did not repaint its restored view."
            }
            Write-Output "$mode opened a painted tool window."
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
# Exercise CPU presentation on the hosted VM, which has no physical laptop lid.
$start.EnvironmentVariables['ANGLE_DEFAULT_PLATFORM'] = 'swiftshader'
$oldDpi = [MainWindowRedraw]::SetThreadDpiAwarenessContext([IntPtr](-4))
try {
    foreach ($role in 'Home', 'Installer') {
        $title = 'GeodomDesk'
        $start.Arguments = ''
        if ($role -eq 'Installer') {
            $title = 'GeodomDesk - Install'
            $start.Arguments = '--install'
        }
        $mainWindow = [IntPtr]::Zero
        $surface = [IntPtr]::Zero
        $process = [Diagnostics.Process]::Start($start)
        try {
            Wait-For {
                $script:mainWindow = [MainWindowRedraw]::FindWindow('GEODOMDESK_RUNNER_WIN32_WINDOW', $title)
                if ($mainWindow -eq [IntPtr]::Zero) { return $false }
                [uint32]$ownerId = 0
                $null = [MainWindowRedraw]::GetWindowThreadProcessId($mainWindow, [ref]$ownerId)
                if ($ownerId -ne $process.Id) { return $false }
                $script:surface = [MainWindowRedraw]::Surface($mainWindow)
                $surface -ne [IntPtr]::Zero -and [MainWindowRedraw]::Fits($mainWindow, $surface)
            } "$role did not show its Flutter view on startup."
            Wait-For { Test-WindowPixels $mainWindow } "$role did not paint its content."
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
            if ($role -eq 'Home') { Test-ToolWindows $start $process }
            Write-Output "$role recovered its Flutter view and content."
        } finally {
            if (!$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
            $process.Dispose()
        }
    }
} finally {
    $null = [MainWindowRedraw]::SetThreadDpiAwarenessContext($oldDpi)
}
