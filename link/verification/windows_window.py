"""Smoke-test the Windows bundle on a private desktop, never the user's desktop.

Uses pywin32 in the test environment only. Requires an interactive Windows session.
"""
from contextlib import contextmanager
import ctypes
from ctypes import wintypes as w
import os
import subprocess
import time
import uuid

if os.name != "nt":
    raise SystemExit("Run on Windows only.")

import win32api
import win32con as wc
import win32event
import win32gui
import win32process

from window_case import exercise


@contextmanager
def isolated_window(case):
    # Never switch desktops or send any events to an existing desktop.
    name = "GeodomLinkTest-" + uuid.uuid4().hex
    api = ctypes.WinDLL("user32", use_last_error=True)
    api.CreateDesktopW.argtypes = [w.LPCWSTR, w.LPCWSTR, w.LPVOID, w.DWORD, w.DWORD, w.LPVOID]
    api.CreateDesktopW.restype = w.HANDLE
    api.CloseDesktop.argtypes = [w.HANDLE]
    api.CloseDesktop.restype = w.BOOL
    rights = wc.DESKTOP_CREATEWINDOW | wc.DESKTOP_ENUMERATE | wc.DESKTOP_READOBJECTS | wc.DESKTOP_WRITEOBJECTS
    desktop = api.CreateDesktopW(name, None, None, 0, rights, None)
    if not desktop:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        startup = win32process.STARTUPINFO()
        startup.lpDesktop = name
        root = case.root
        exe = str(root / "GeodomLink.exe")
        proc, thread, pid, _ = win32process.CreateProcess(
            exe, subprocess.list2cmdline([exe]), None, None, False,
            wc.CREATE_NO_WINDOW, case.env, str(root), startup)
        thread.Close()
        try:
            handles = []
            def match(hwnd, _):
                if (win32process.GetWindowThreadProcessId(hwnd)[1] == pid
                        and win32gui.IsWindowVisible(hwnd)
                        and win32gui.GetWindowText(hwnd) == "GeodomLink"):
                    handles.append(hwnd)
                return True

            deadline = time.monotonic() + 35
            while time.monotonic() < deadline:
                if win32event.WaitForSingleObject(proc, 100) == wc.WAIT_OBJECT_0:
                    raise AssertionError(("early exit", win32process.GetExitCodeProcess(proc)))
                handles.clear()
                win32gui.EnumDesktopWindows(desktop, match, None)
                if len(handles) == 1 and case.marker.is_file():
                    break
            else:
                raise AssertionError(("no ready window on private desktop", len(handles)))
            yield proc, pid, handles[0]
        finally:
            if win32event.WaitForSingleObject(proc, 0) == wc.WAIT_TIMEOUT:
                win32process.TerminateProcess(proc, 1)
                win32event.WaitForSingleObject(proc, 5000)
            proc.Close()
    finally:
        if not api.CloseDesktop(desktop):
            raise ctypes.WinError(ctypes.get_last_error())


def run(case, settle):
    with isolated_window(case) as (proc, pid, hwnd):
        case.ready(settle)
        left, top, right, bottom = win32gui.GetClientRect(hwnd)
        assert right > left and bottom > top
        assert win32process.GetWindowThreadProcessId(hwnd)[1] == pid
        # The outer frame must fit the monitor including at high DPI.
        # Compare dimensions in the same coordinate space. The non-client
        # frame can extend a few pixels beyond a monitor when maximized.
        if win32gui.GetWindowPlacement(hwnd)[1] == wc.SW_SHOWNORMAL:
            monitor = win32api.MonitorFromWindow(hwnd, wc.MONITOR_DEFAULTTONEAREST)
            x1, y1, x2, y2 = win32api.GetMonitorInfo(monitor)["Work"]
            l, t, r, b = win32gui.GetWindowRect(hwnd)
            assert 0 < r-l <= x2-x1+1 and 0 < b-t <= y2-y1+1, (
                "window exceeds work area", (r-l, b-t), (x2-x1, y2-y1))
        start = time.monotonic()
        # Windows may queue more close requests while the first is pending.
        requests = 3 if case.peer is not None and settle < 1 else 1
        for _ in range(requests):
            win32gui.PostMessage(hwnd, wc.WM_CLOSE, 0, 0)
        assert win32event.WaitForSingleObject(proc, 10000) == wc.WAIT_OBJECT_0
        rc = win32process.GetExitCodeProcess(proc)
        assert rc == 0, ("exit code", rc)
        case.exited(start, right-left, bottom-top, settle, requests)


if __name__ == "__main__":
    exercise(run, __doc__)
