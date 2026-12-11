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
    throw $Failure
}

$process = Start-Process -FilePath $Client -ArgumentList '--no-server' -WindowStyle Hidden -PassThru
try {
    Wait-For {
        $script:mainWindow = [MainWindowRedraw]::FindWindow('GEODOMDESK_RUNNER_WIN32_WINDOW', 'GeodomDesk')
        if ($mainWindow -eq [IntPtr]::Zero) { return $false }
        $script:surface = [MainWindowRedraw]::Surface($mainWindow)
        $surface -ne [IntPtr]::Zero
    } 'The installed main window did not create a Flutter view.'
    [uint32]$ownerId = 0
    $null = [MainWindowRedraw]::GetWindowThreadProcessId($mainWindow, [ref]$ownerId)
    if ((Get-Process -Id $ownerId).Path -ne (Resolve-Path -LiteralPath $Client).Path) {
        throw 'The window belongs to a different executable.'
    }
    $null = [MainWindowRedraw]::ShowWindow($mainWindow, 4)
    Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'The initial Flutter view did not fill the main window.'
    # Let the startup watchdog expire so it cannot satisfy the reopen check.
    Start-Sleep -Seconds 8
    $null = [MainWindowRedraw]::ShowWindow($mainWindow, 0)
    [MainWindowRedraw]::HideSurface($surface)
    $null = [MainWindowRedraw]::ShowWindow($mainWindow, 4)
    Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'Showing the main window left a blank surface.'

    [MainWindowRedraw]::HideSurface($surface)
    $launcher = Start-Process -FilePath $Client -WindowStyle Hidden -PassThru
    try {
        Wait-For { [MainWindowRedraw]::Fits($mainWindow, $surface) } 'Reopening the visible main window left a blank surface.'
    } finally { $launcher.Dispose() }
    Write-Output 'The Flutter view recovered after show and shortcut reopen.'
} finally {
    if (!$process.HasExited) { $process.Kill(); $null = $process.WaitForExit(5000) }
    $process.Dispose()
}
