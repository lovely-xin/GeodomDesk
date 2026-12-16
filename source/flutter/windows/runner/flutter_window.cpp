#include "flutter_window.h"

#include <desktop_multi_window/desktop_multi_window_plugin.h>
#include <texture_rgba_renderer/texture_rgba_renderer_plugin_c_api.h>
#include <flutter_gpu_texture_renderer/flutter_gpu_texture_renderer_plugin_c_api.h>

#include "flutter/generated_plugin_registrant.h"

#include <flutter/event_channel.h>
#include <flutter/event_sink.h>
#include <flutter/event_stream_handler_functions.h>
#include <flutter/method_channel.h>
#include <flutter/standard_method_codec.h>

#include <flutter_windows.h>
#include <windows.h>
#include <commctrl.h>
#include <shobjidl_core.h>

#include <cstring>
#include <optional>
#include <memory>

#include "win32_desktop.h"

namespace {

// Never change a visible manager (including a pending approval or a window
// the user has minimized). The usual Flutter show/position path takes focus.
bool PresentTerminalInTaskbar(HWND window, const flutter::EncodableValue* args) {
  if (!IsWindow(window)) return false;
  if (IsWindowVisible(window)) return true;

  if (!args || !std::holds_alternative<flutter::EncodableList>(*args)) return false;
  const auto& size = std::get<flutter::EncodableList>(*args);
  if (size.size() != 2 || !std::holds_alternative<int>(size[0]) ||
      !std::holds_alternative<int>(size[1])) {
    return false;
  }

  const HMONITOR display = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
  MONITORINFO monitor{};
  monitor.cbSize = sizeof(monitor);
  if (!GetMonitorInfoW(display, &monitor)) return false;
  const int dpi = static_cast<int>(FlutterDesktopGetDpiForMonitor(display));
  const int width = MulDiv(std::get<int>(size[0]), dpi, 96);
  const int height = MulDiv(std::get<int>(size[1]), dpi, 96);
  if (width <= 0 || height <= 0 ||
      !SetWindowPos(window, nullptr, monitor.rcWork.right - width,
                    monitor.rcWork.top, width, height,
                    SWP_NOZORDER | SWP_NOACTIVATE)) {
    return false;
  }
  ShowWindow(window, SW_SHOWMINNOACTIVE);
  if (!IsWindowVisible(window) || !IsIconic(window)) return false;

  // The CM is initially removed from the taskbar in CreateAndShow.
  ITaskbarList* taskbar = nullptr;
  if (FAILED(CoCreateInstance(CLSID_TaskbarList, nullptr, CLSCTX_INPROC_SERVER,
                              IID_PPV_ARGS(&taskbar)))) {
    return false;
  }
  const bool added = SUCCEEDED(taskbar->HrInit()) &&
                     SUCCEEDED(taskbar->AddTab(window));
  taskbar->Release();
  return added;
}

// The engine owns presentation, including windows created by plugins. A
// software Flutter view cannot sample GPU or pixel-buffer textures. Inform
// the shared decoder before the Dart isolate can request its first video.
bool ConfigureVideoRendering(HWND child) {
  if (reinterpret_cast<INT_PTR>(GetPropW(child, L"GeodomDesk.Presentation")) != 2) {
    return true;
  }
  const auto core = GetModuleHandleW(L"librustdesk.dll");
  const auto entry = core ? GetProcAddress(core, "geodomdesk_use_software_frames")
                          : nullptr;
  int (*use_software)() = nullptr;
  static_assert(sizeof(entry) == sizeof(use_software));
  std::memcpy(&use_software, &entry, sizeof(use_software));
  if (use_software && use_software()) {
    SetPropW(child, L"GeodomDesk.SoftwareFrames", reinterpret_cast<HANDLE>(static_cast<INT_PTR>(1)));
  } else {
    OutputDebugStringW(L"GeodomDesk: software frame delivery unavailable.\n");
  }
  return false;
}

// Initial sizing can race the first frame. The patched engine accepts a
// redraw while resizing, so recovery never needs a zero-width intermediate.
constexpr UINT_PTR kForceRedrawTimerId = 0xFB15;
constexpr UINT kForceRedrawIntervalMs = 200;
constexpr UINT kForceRedrawMaxTries = 25;

void RestoreChildBounds(HWND parent, HWND child) {
  RECT bounds{};
  RECT current{};
  if (!child || !GetClientRect(parent, &bounds) ||
      !GetClientRect(child, &current) || IsRectEmpty(&bounds)) {
    return;
  }
  if (IsWindowVisible(child) && EqualRect(&bounds, &current)) {
    return;
  }
  SetWindowPos(child, nullptr, 0, 0, bounds.right, bounds.bottom,
               SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE |
                   SWP_SHOWWINDOW);
}

// Queue recovery after the native show/resize has finished. A plugin can
// handle a parent's show message or resize the child later in the same pass.
bool NeedsSessionBounds(HWND child) {
  RECT bounds{};
  return GetClientRect(child, &bounds) &&
         (!IsWindowVisible(child) || IsRectEmpty(&bounds));
}

LRESULT CALLBACK WatchSessionView(HWND window, UINT message, WPARAM wparam,
                                  LPARAM lparam, UINT_PTR id, DWORD_PTR data) {
  constexpr UINT kRestoreView = WM_APP + 0x216;
  const HWND child = reinterpret_cast<HWND>(data);
  bool recheck = false;
  switch (message) {
    case WM_NCDESTROY:
      if (window == child) RemovePropW(child, L"GeodomDesk.SoftwareFrames");
      RemoveWindowSubclass(window, WatchSessionView, id);
      break;
    case kRestoreView:
      if (window != child && GetParent(child) == window &&
          IsWindowVisible(window) && !IsIconic(window)) {
        if (NeedsSessionBounds(child)) {
          RestoreChildBounds(window, child);
        } else {
          InvalidateRect(child, nullptr, FALSE);
        }
      }
      return 0;
    case WM_SHOWWINDOW:
      recheck = wparam != 0;
      break;
    case WM_WINDOWPOSCHANGED: {
      const auto* pos = reinterpret_cast<const WINDOWPOS*>(lparam);
      recheck = (pos->flags & SWP_SHOWWINDOW) ||
                (window == child && !(pos->flags & SWP_NOSIZE) &&
                 (pos->cx == 0 || pos->cy == 0));
      break;
    }
    case WM_SIZE:
      recheck = window != child && wparam != SIZE_MINIMIZED && NeedsSessionBounds(child);
      break;
    case WM_DISPLAYCHANGE:
      recheck = window != child;
      break;
    case WM_POWERBROADCAST:
      recheck = window != child && wparam == PBT_APMRESUMEAUTOMATIC;
      break;
  }
  if (recheck) {
    if (HWND parent = GetParent(child)) PostMessageW(parent, kRestoreView, 0, 0);
  }
  return DefSubclassProc(window, message, wparam, lparam);
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {}

void FlutterWindow::ScheduleRedraw(HWND hwnd) {
  force_redraw_tries_ = 0;
  SetTimer(hwnd, kForceRedrawTimerId, kForceRedrawIntervalMs, nullptr);
}

bool FlutterWindow::OnCreate() {
  first_frame_rendered_ = std::make_shared<std::atomic_bool>(false);
  force_redraw_tries_ = 0;
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    flutter_controller_.reset();
    return false;
  }
  ConfigureVideoRendering(flutter_controller_->view()->GetNativeWindow());
  RegisterPlugins(flutter_controller_->engine());

  flutter::MethodChannel<> channel(
    flutter_controller_->engine()->messenger(),
    "org.rustdesk.rustdesk/host",
    &flutter::StandardMethodCodec::GetInstance());

  channel.SetMethodCallHandler(
    [window = GetHandle()](const flutter::MethodCall<>& call,
                           std::unique_ptr<flutter::MethodResult<>> result) {
      if (call.method_name() == "setCmApprovalTopmost") {
        // Unlike the window plugin, never activate on a Z-order change. In
        // particular, dismissing a request must not reactivate a hidden CM.
        const bool* pending = call.arguments()
                                  ? std::get_if<bool>(call.arguments())
                                  : nullptr;
        if (!pending || !SetWindowPos(window, *pending ? HWND_TOPMOST : HWND_NOTOPMOST,
                                      0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE |
                                          SWP_NOACTIVATE | SWP_NOOWNERZORDER)) {
          result->Error("cm_topmost", "Failed to update approval window order");
          return;
        }
        result->Success();
      } else if (call.method_name() == "presentTerminalInTaskbar") {
        result->Success(PresentTerminalInTaskbar(window, call.arguments()));
      } else if (call.method_name() == "bumpMouse") {
        auto arguments = call.arguments();

        int dx = 0, dy = 0;

        if (std::holds_alternative<flutter::EncodableMap>(*arguments)) {
          auto argsMap = std::get<flutter::EncodableMap>(*arguments);

          auto dxIt = argsMap.find(flutter::EncodableValue("dx"));
          auto dyIt = argsMap.find(flutter::EncodableValue("dy"));

          if ((dxIt != argsMap.end()) && std::holds_alternative<int>(dxIt->second)) {
            dx = std::get<int>(dxIt->second);
          }
          if ((dyIt != argsMap.end()) && std::holds_alternative<int>(dyIt->second)) {
            dy = std::get<int>(dyIt->second);
          }
        } else if (std::holds_alternative<flutter::EncodableList>(*arguments)) {
          auto argsList = std::get<flutter::EncodableList>(*arguments);

          if ((argsList.size() >= 1) && std::holds_alternative<int>(argsList[0])) {
            dx = std::get<int>(argsList[0]);
          }
          if ((argsList.size() >= 2) && std::holds_alternative<int>(argsList[1])) {
            dy = std::get<int>(argsList[1]);
          }
        }

        bool succeeded = Win32Desktop::BumpMouse(dx, dy);

        result->Success(succeeded);
      } else {
        result->NotImplemented();
      }
    });

  DesktopMultiWindowSetWindowCreatedCallback([](void *controller) {
    auto *flutter_view_controller =
        reinterpret_cast<flutter::FlutterViewController *>(controller);
    auto *registry = flutter_view_controller->engine();
    const HWND child = flutter_view_controller->view()->GetNativeWindow();
    const DWORD_PTR view = reinterpret_cast<DWORD_PTR>(child);
    SetWindowSubclass(GetParent(child), WatchSessionView, 1, view);
    SetWindowSubclass(child, WatchSessionView, 1, view);
    if (ConfigureVideoRendering(child)) {
      TextureRgbaRendererPluginCApiRegisterWithRegistrar(
          registry->GetRegistrarForPlugin("TextureRgbaRendererPlugin"));
      FlutterGpuTextureRendererPluginCApiRegisterWithRegistrar(
          registry->GetRegistrarForPlugin("FlutterGpuTextureRendererPluginCApi"));
    }
  });
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  // See the comment on kForceRedrawTimerId above.
  flutter_controller_->engine()->SetNextFrameCallback(
      [frame_rendered = first_frame_rendered_]() {
        frame_rendered->store(true, std::memory_order_relaxed);
      });
  // Closing the lid need not change the display topology or suspend Windows.
  lid_notification_ = RegisterPowerSettingNotification(
      GetHandle(), &GUID_LIDSWITCH_STATE_CHANGE, DEVICE_NOTIFY_WINDOW_HANDLE);
  ScheduleRedraw(GetHandle());

  return true;
}

void FlutterWindow::OnDestroy() {
  if (flutter_controller_ && flutter_controller_->view()) {
    RemovePropW(flutter_controller_->view()->GetNativeWindow(),
                L"GeodomDesk.SoftwareFrames");
  }
  if (lid_notification_) {
    UnregisterPowerSettingNotification(lid_notification_);
    lid_notification_ = nullptr;
  }
  if (GetHandle()) {
    KillTimer(GetHandle(), kForceRedrawTimerId);
  }
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // Observe changes before plugins can consume the window message. The timer
  // runs after show/restore has established the final client bounds.
  if (flutter_controller_) {
    bool refresh = message == kRefreshOnReopen || message == WM_DISPLAYCHANGE ||
                   (message == WM_SHOWWINDOW && wparam);
    if (message == WM_SIZE) {
      refresh = was_minimized_ && wparam != SIZE_MINIMIZED;
      was_minimized_ = wparam == SIZE_MINIMIZED;
    } else if (message == WM_POWERBROADCAST) {
      if (wparam == PBT_POWERSETTINGCHANGE && lparam) {
        auto setting = reinterpret_cast<const POWERBROADCAST_SETTING*>(lparam);
        refresh = IsEqualGUID(setting->PowerSetting, GUID_LIDSWITCH_STATE_CHANGE);
      } else {
        refresh = wparam == PBT_APMRESUMEAUTOMATIC;
      }
    }
    if (refresh) {
      ScheduleRedraw(hwnd);
    }
    if (message == kRefreshOnReopen) {
      return 0;
    }
  }

  if (message == WM_TIMER && wparam == kForceRedrawTimerId) {
    if (!flutter_controller_ || !IsWindowVisible(hwnd) || IsIconic(hwnd)) {
      KillTimer(hwnd, kForceRedrawTimerId);
    } else if (++force_redraw_tries_ > kForceRedrawMaxTries) {
      OutputDebugStringA("GeodomDesk: Flutter first frame timed out.\n");
      KillTimer(hwnd, kForceRedrawTimerId);
    } else {
      if (first_frame_rendered_->load(std::memory_order_relaxed)) {
        KillTimer(hwnd, kForceRedrawTimerId);
      }
      RestoreChildBounds(hwnd, flutter_controller_->view()->GetNativeWindow());
      flutter_controller_->ForceRedraw();
    }
    return 0;
  }

  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  switch (message) {
    case WM_FONTCHANGE:
      if (flutter_controller_) {
        flutter_controller_->engine()->ReloadSystemFonts();
      }
      break;
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
