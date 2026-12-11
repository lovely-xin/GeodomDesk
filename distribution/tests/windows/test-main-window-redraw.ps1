param([Parameter(Mandatory=$true)][string]$Client)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true') { throw 'Run the window test on a disposable Windows runner.' }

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
    public static string Describe(IntPtr window) {
        Rect r;
        return GetClientRect(window, out r)
             ? String.Format("{0}x{1} visible={2}", r.Right, r.Bottom, IsWindowVisible(window))
             : "missing";
    }
    public static IntPtr Surface(IntPtr window) { return FindWindowEx(window, IntPtr.Zero, "FLUTTERVIEW", null); }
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

$mainWindow = [IntPtr]::Zero
$surface = [IntPtr]::Zero
$start = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Client).Path)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$oldDpi = [MainWindowRedraw]::SetThreadDpiAwarenessContext([IntPtr](-4))
$process = [Diagnostics.Process]::Start($start)
try {
    Wait-For {
        $script:mainWindow = [MainWindowRedraw]::FindWindow('GEODOMDESK_RUNNER_WIN32_WINDOW', 'GeodomDesk')
        if ($mainWindow -eq [IntPtr]::Zero) { return $false }
        [uint32]$ownerId = 0
        $null = [MainWindowRedraw]::GetWindowThreadProcessId($mainWindow, [ref]$ownerId)
        if ($ownerId -ne $process.Id) { return $false }
        $script:surface = [MainWindowRedraw]::Surface($mainWindow)
        $surface -ne [IntPtr]::Zero -and [MainWindowRedraw]::Fits($mainWindow, $surface)
    } 'The installed main window did not show a full-size Flutter view on startup.'
    # Let the startup watchdog expire so it cannot satisfy the reopen check.
    Start-Sleep -Seconds 8
    $null = [MainWindowRedraw]::ShowWindow($mainWindow, 0)
    [MainWindowRedraw]::HideSurface($surface)
    $null = [MainWindowRedraw]::ShowWindow($mainWindow, 4)
    Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'Showing the main window left a blank surface.'

    [MainWindowRedraw]::HideSurface($surface)
    $launcher = [Diagnostics.Process]::Start($start)
    try {
        Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'Reopening the visible main window left a blank surface.'
    } finally { $launcher.Dispose() }
    Write-Output 'The Flutter view recovered after show and shortcut reopen.'
} finally {
    if (!$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
    $process.Dispose()
    $null = [MainWindowRedraw]::SetThreadDpiAwarenessContext($oldDpi)
}
