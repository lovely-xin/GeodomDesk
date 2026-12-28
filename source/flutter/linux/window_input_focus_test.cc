// Private Xvfb test. No desktop, network or physical input devices required.
#ifdef NDEBUG
#undef NDEBUG
#endif
#include <cassert>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>
#include "window_input_focus.h"

static void drain() {
  GdkDisplay* d = gdk_display_get_default();
  gdk_display_sync(d);
  for (int i = 0; i < 20; ++i) {
    while (g_main_context_iteration(nullptr, FALSE)) {}
    g_usleep(500);
  }
}

int main(int argc, char** argv) {
  const char* isolated = std::getenv("DESK_ISOLATED_DISPLAY");
  if (!isolated || std::strcmp(isolated, "1") != 0) {
    std::fputs("Run this test in a private Xvfb display.\n", stderr);
    return EXIT_FAILURE;
  }
  gtk_init(&argc, &argv);
  Display* other = XOpenDisplay(nullptr);
  assert(other);
  const Window root = DefaultRootWindow(other);
  Window extra = XCreateSimpleWindow(other, root, 0, 0, 100, 60, 0, 0, 0);
  XMapWindow(other, extra);
  auto select = [&](Window target) {
    XSetInputFocus(other, target, RevertToPointerRoot, CurrentTime);
    XSync(other, False);
    drain();
  };
  auto capture = [&]() {
    assert(XGrabKeyboard(other, root, True, GrabModeAsync, GrabModeAsync,
                         CurrentTime) == GrabSuccess);
    XSync(other, False);
    drain();
  };
  auto release = [&]() {
    XUngrabKeyboard(other, CurrentTime);
    XSync(other, False);
    drain();
  };
  for (int pass = 0; pass != 4; ++pass) {
    GtkWidget* widget = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    gtk_widget_set_size_request(widget, 640, 360);
    gtk_window_move(GTK_WINDOW(widget), 128, 64);
    if (pass & 1) gtk_widget_show_all(widget);
    std::vector<int> events;
    auto* observer = new WindowInputFocus(GTK_WINDOW(widget), [](bool active, gpointer ctx) {
      static_cast<std::vector<int>*>(ctx)->push_back(active);
    }, &events);
    gtk_widget_show_all(widget);
    drain();
    auto id = GDK_WINDOW_XID(gtk_widget_get_window(widget));
    select(extra);
    XWarpPointer(other, None, id, 0, 0, 0, 0, 110, 110);
    XSync(other, False);
    drain();
    assert(events.empty());
    observer->Listen(true);
    assert(events == std::vector<int>({0}));
    select(id);
    for (int i = 0; i != 20; ++i) {
      const auto count = events.size();
      assert(events.back() == 1);
      capture();
      assert(events.size() == count);
      select(extra);
      assert(events.size() == count + 1 && events.back() == 0);
      if (i & 1) release();
      select(id);
      if (!(i & 1)) release();
      assert(events.size() == count + 2 && events.back() == 1);
    }
    assert(events.size() == 42);
    observer->Listen(false);
    select(extra);
    assert(events.size() == 42);
    observer->Listen(true);
    assert(events.size() == 43 && events.back() == 0);
    select(id);
    gtk_widget_hide(widget);
    gtk_widget_unrealize(widget);
    drain();
    assert(!events.back());
    gtk_widget_show_all(widget);
    drain();
    select(GDK_WINDOW_XID(gtk_widget_get_window(widget)));
    assert(events.back());
    delete observer;
    const auto end = events.size();
    select(extra);
    gtk_widget_destroy(widget);
    drain();
    assert(events.size() == end);
  }
  XDestroyWindow(other, extra);
  XCloseDisplay(other);
  puts("80 grabs, 160 focus changes, 4 reattaches and 4 teardown cycles passed");
}
