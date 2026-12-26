#pragma once

#include <gtk/gtk.h>
#ifdef GDK_WINDOWING_X11
#include <gdk/gdkx.h>
#endif

// GTK treats XGrabKeyboard itself as a blur, then omits the window switch
// that happens during the grab. Observe the top-level focus independently
// of the grab. No polling, pointer motion, or key events are needed.
class WindowInputFocus {
 public:
  using Callback = void (*)(bool, gpointer);
  WindowInputFocus(GtkWindow* window, Callback changed, gpointer data)
      : window_(window), changed_(changed), data_(data) {
    g_signal_connect(window_, "realize", G_CALLBACK(Realize), this);
    g_signal_connect(window_, "unrealize", G_CALLBACK(Unrealize), this);
    g_signal_connect(window_, "notify::is-active", G_CALLBACK(Active), this);
    if (gtk_widget_get_realized(GTK_WIDGET(window_))) Attach();
  }

  WindowInputFocus(const WindowInputFocus&) = delete;
  WindowInputFocus& operator=(const WindowInputFocus&) = delete;

  ~WindowInputFocus() {
    listening_ = false;
    g_signal_handlers_disconnect_by_data(window_, this);
    Detach();
  }

  void Listen(bool enabled) {
    listening_ = enabled;
    if (enabled) Publish(true);
  }

 private:
  static void Realize(GtkWidget*, WindowInputFocus* self) { self->Attach(); }
  static void Unrealize(GtkWidget*, WindowInputFocus* self) { self->Detach(); }

  static void Active(GtkWidget*, GParamSpec*, WindowInputFocus* self) {
    if (!self->x11_) self->Publish();
  }

  void Attach() {
    surface_ = gtk_widget_get_window(GTK_WIDGET(window_));
#ifdef GDK_WINDOWING_X11
    if (surface_ && GDK_IS_X11_WINDOW(surface_)) {
      Display* d = GDK_WINDOW_XDISPLAY(surface_);
      const Window id = GDK_WINDOW_XID(surface_);
      XWindowAttributes attrs{};
      if (XGetWindowAttributes(d, id, &attrs)) {
        // GTK can use XI2, without selecting the core focus events.
        XSelectInput(d, id, attrs.your_event_mask | FocusChangeMask);
        gdk_window_add_filter(surface_, Filter, this);
        x11_ = true;
      }
    }
#endif
    Publish();
  }

  void Detach() {
#ifdef GDK_WINDOWING_X11
    if (x11_) gdk_window_remove_filter(surface_, Filter, this);
#endif
    x11_ = false;
    surface_ = nullptr;
    Publish();
  }

#ifdef GDK_WINDOWING_X11
  static GdkFilterReturn Filter(GdkXEvent* native, GdkEvent*, gpointer data) {
    const auto* event = static_cast<XEvent*>(native);
    if ((event->type == FocusIn || event->type == FocusOut) &&
        event->xfocus.mode != NotifyGrab && event->xfocus.mode != NotifyUngrab) {
      static_cast<WindowInputFocus*>(data)->Publish();
    }
    return GDK_FILTER_CONTINUE;
  }
#endif

  bool Focused() const {
    if (!surface_) return false;
#ifdef GDK_WINDOWING_X11
    if (x11_) {
      Window focus = None;
      int revert;
      XGetInputFocus(GDK_WINDOW_XDISPLAY(surface_), &focus, &revert);
      // With pointer focus the Dart image region decides ownership.
      if (focus == PointerRoot || focus == GDK_WINDOW_XID(surface_)) return true;
      if (focus == None) return false;
      auto* child = gdk_x11_window_lookup_for_display(
          gdk_window_get_display(surface_), focus);
      return child && gdk_window_get_toplevel(child) == surface_;
    }
#endif
    return gtk_window_is_active(window_);
  }

  void Publish(bool force = false) {
    if (!listening_) return;
    const bool focused = Focused();
    if (!force && focused == focused_) return;
    focused_ = focused;
    changed_(focused, data_);
  }

  GtkWindow* const window_;
  const Callback changed_;
  gpointer const data_;
  GdkWindow* surface_ = nullptr;
  bool x11_ = false;
  bool listening_ = false;
  bool focused_ = false;
};
