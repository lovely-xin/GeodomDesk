"""Test only the packaged Linux window on a private xvfb-run display."""
import ctypes as c
import ctypes.util
import os
import re
import subprocess as sp
import time

from window_case import exercise

if not (re.fullmatch(r":\d+", os.environ.get("DISPLAY", "")) and
        int(os.environ["DISPLAY"][1:]) >= 90 and
        "xvfb-run." in os.environ.get("XAUTHORITY", "") and
        os.environ.get("GDK_BACKEND") == "x11"):
    raise SystemExit("Run in xvfb-run -a with GDK_BACKEND=x11 only.")

import gi
gi.require_version("Gdk", "3.0")
gi.require_version("GdkX11", "3.0")
from gi.repository import Gdk, GdkX11


class Event(c.Structure):
    _fields_ = [("type", c.c_int), ("serial", c.c_ulong), ("send", c.c_int),
                ("display", c.c_void_p), ("window", c.c_ulong), ("message", c.c_ulong),
                ("format", c.c_int), ("data", c.c_long * 5), ("padding", c.c_long * 24)]


def close_window(xid):
    x = c.CDLL(ctypes.util.find_library("X11"))
    x.XOpenDisplay.restype = c.c_void_p
    x.XInternAtom.restype = c.c_ulong
    d = c.c_void_p(x.XOpenDisplay(None))
    assert d
    try:
        event = Event(type=33, display=d, window=xid, format=32)
        event.message = x.XInternAtom(d, b"WM_PROTOCOLS", 0)
        event.data[0] = x.XInternAtom(d, b"WM_DELETE_WINDOW", 0)
        assert x.XSendEvent(d, c.c_ulong(xid), 0, c.c_long(0), c.byref(event))
        x.XSync(d, 0)
    finally:
        x.XCloseDisplay(d)


def run(case, settle, image=None):
    gui = sp.Popen([str(case.root / "geodomlink")], env=case.env)
    try:
        end = time.monotonic() + 35
        while not case.marker.is_file():
            assert gui.poll() is None, gui.returncode
            assert time.monotonic() < end, "workspace did not start"
            time.sleep(.15)
        case.ready(settle)
        root_tree = sp.check_output(["xwininfo", "-root", "-tree"], text=True)
        match = re.search(r'^\s*(0x[0-9a-fA-F]+) "GeodomLink".*?\s(\d+)x(\d+)\+', root_tree, re.M)
        assert match, "No GeodomLink window found in the virtual display"
        xid = int(match.group(1), 16)
        display = Gdk.Display.get_default()
        win = GdkX11.X11Window.foreign_new_for_display(display, xid)
        assert win is not None
        width, height = int(match.group(2)), int(match.group(3))
        # xwininfo reports physical pixels, GTK reports the scaled work area.
        area = display.get_monitor_at_window(win).get_workarea()
        scale = win.get_scale_factor()
        assert min(900, area.width * 3 // 4) * scale <= width <= area.width * scale
        assert min(620, area.height * 3 // 4) * scale <= height <= area.height * scale
        for _ in range(35):
            time.sleep(.25)
            shot = Gdk.pixbuf_get_from_window(win, 0, 0, win.get_width(), win.get_height())
            pixels = shot.get_pixels()
            stride = shot.get_n_channels()
            if sum(1 for i in range(0, len(pixels)-3, stride*71)
                   if pixels[i+2] > pixels[i]+60) > width*height/71*.025:
                break
        else:
            raise AssertionError("No painted collaboration panel")
        if image:
            shot.savev(image, "png", [], [])
        start = time.monotonic()
        close_window(xid)
        gui.wait(timeout=10)
        assert gui.returncode == 0, f"GeodomLink exit code {gui.returncode}"
        case.exited(start, width, height, settle)
    finally:
        if gui.poll() is None:
            gui.terminate()
            gui.wait(timeout=5)


if __name__ == "__main__":
    exercise(run, __doc__, screenshots=True)
