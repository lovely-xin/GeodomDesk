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

#include <windows.h>
#include <commctrl.h>
#include <powrprof.h>

#include <optional>
#include <memory>

#include "utility_window_factory.h"
#include "win32_desktop.h"

namespace {

// Flutter 3.24 selects its CPU renderer if ANGLE cannot initialize a GL
// device. A lid-equipped PC can lose Intel presentation while the LCD still
// reports an active mode. The runner creates the home, installer and connection
// manager. Text and file tools use the same scope around plugin window creation.
class ScopedAppWindowRenderer {
 public:
  ScopedAppWindowRenderer() {
    SYSTEM_POWER_CAPABILITIES power{};
    if (!GetPwrCapabilities(&power) || !power.LidPresent) {
      return;
    }
    // Preserve an explicit launcher preference, including an empty one.
    SetLastError(ERROR_SUCCESS);
    if (GetEnvironmentVariableW(kPlatform, nullptr, 0) == 0 &&
        GetLastError() == ERROR_ENVVAR_NOT_FOUND) {
      applied_ = SetEnvironmentVariableW(kPlatform, L"swiftshader") != FALSE;
    }
  }

  ~ScopedAppWindowRenderer() {
    if (applied_) SetEnvironmentVariableW(kPlatform, nullptr);
  }

  ScopedAppWindowRenderer(const ScopedAppWindowRenderer&) = delete;
  ScopedAppWindowRenderer& operator=(const ScopedAppWindowRenderer&) = delete;

 private:
  static constexpr const wchar_t* kPlatform = L"ANGLE_DEFAULT_PLATFORM";
  bool applied_ = false;
};

void RegisterUtilityWindowFactory(flutter::FlutterEngine* engine) {
  flutter::MethodChannel<> channel(engine->messenger(),
      "org.geodomdesk/windows/utility-window",
      &flutter::StandardMethodCodec::GetInstance());
  channel.SetMethodCallHandler([](const flutter::MethodCall<>& call,
                                  std::unique_ptr<flutter::MethodResult<>> result) {
    if (call.method_name() != "create") {
      result->NotImplemented();
      return;
    }
    const auto* args = call.arguments();
    const auto* json = args ? std::get_if<std::string>(args) : nullptr;
    if (!json) {
      result->Error("invalid_arguments", "Expected window arguments as JSON.");
      return;
    }
    std::int64_t id;
    {
      // Create the engine synchronously on the platform thread; release the
      // preference before another window (including a video view) can open.
      const ScopedAppWindowRenderer renderer;
      id = GeodomDeskCreateUtilityWindow(json->data(), json->size());
    }
    result->Success(flutter::EncodableValue(id));
  });
}

// If the window is resized between the creation of the Flutter surface and the
// present of the first frame - which is what the PowerToys FancyZones option
// "Move newly created windows to their last known zone" does - the embedder's
// resize synchronization enters kResizeStarted and from then on only presents
// frames that match the new size. A frame already generated for the old size
// is rejected, nothing schedules a matching one, and the window stays white
// until a real resize re-enters OnWindowSizeChanged, which resets the resize
// target and resends the window metrics. That is why minimize/restore heals
// it; ForceChildRefresh() below does the same programmatically.
// https://github.com/rustdesk/rustdesk/issues/6756
// https://github.com/flutter/flutter/issues/159630
//
// The timer below drives that recovery. Two subtleties, verified against the
// embedder sources (identical in 3.24.5 and 3.44.0):
// - FlutterViewController::ForceRedraw() only schedules a frame when NO resize
//   is pending (resize_status_ == kDone), so it cannot heal the wedge above.
//   It is kept as a cheap first kick for the case it was designed for: a
//   window created hidden and shown later, with nothing scheduling a frame.
// - The SetNextFrameCallback used to detect the first frame fires when a frame
//   is GENERATED (raster thread), even if the resize gate then rejects its
//   present. So it must not be the only stop condition: one final
//   ForceChildRefresh() is issued to guarantee a present at the current size.
//   Note this premise is not load-bearing, and the redundancy is deliberate:
//   if the callback in fact only fired on a successful present, then
//   first_frame_rendered_ would stay false and the timer below would keep
//   nudging until it healed.
constexpr UINT_PTR kForceRedrawTimerId = 0xFB15;
constexpr UINT kForceRedrawIntervalMs = 200;
// Give up eventually (with a log), so a genuinely stuck engine doesn't keep a
// timer alive forever. 25 * 200ms covers slow starts comfortably.
constexpr UINT kForceRedrawMaxTries = 25;
// The first ticks use the cheap ForceRedraw(); later ticks use
// ForceChildRefresh(), which may block the platform thread for up to 2x100ms
// per call (each nudge re-enters the 100ms resize wait).
constexpr UINT kForceRedrawCheapTries = 2;

// A nonzero intermediate width can time out before Flutter resizes its surface.
// Restoring the old width then leaves that intermediate resize pending. Zero
// width resends metrics without creating a new resize target, as in the plugin.
void ForceChildRefresh(HWND parent, HWND child) {
  RECT bounds{};
  if (!child || !GetClientRect(parent, &bounds) || bounds.right <= 0 ||
      bounds.bottom <= 0) {
    return;
  }
  // A hidden or zero-sized child cannot supply its own restore dimensions.
  constexpr UINT flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOMOVE |
                         SWP_NOACTIVATE | SWP_FRAMECHANGED;
  SetWindowPos(child, nullptr, 0, 0, 0, bounds.bottom, flags);
  SetWindowPos(child, nullptr, 0, 0, bounds.right, bounds.bottom,
               flags | SWP_SHOWWINDOW);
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
      RemoveWindowSubclass(window, WatchSessionView, id);
      break;
    case kRestoreView:
      if (window != child && GetParent(child) == window &&
          IsWindowVisible(window) && !IsIconic(window) && NeedsSessionBounds(child)) {
        ForceChildRefresh(window, child);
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
  {
    // Engine construction is synchronous and precedes remote-window plugins.
    const ScopedAppWindowRenderer renderer;
    flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
        frame.right - frame.left, frame.bottom - frame.top, project_);
  }
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    flutter_controller_.reset();
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  RegisterUtilityWindowFactory(flutter_controller_->engine());

  flutter::MethodChannel<> channel(
    flutter_controller_->engine()->messenger(),
    "org.rustdesk.rustdesk/host",
    &flutter::StandardMethodCodec::GetInstance());

  channel.SetMethodCallHandler(
    [](const flutter::MethodCall<>& call, std::unique_ptr<flutter::MethodResult<>> result) {
      if (call.method_name() == "bumpMouse") {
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
      }
    });

  DesktopMultiWindowSetWindowCreatedCallback([](void *controller) {
    auto *flutter_view_controller =
        reinterpret_cast<flutter::FlutterViewController *>(controller);
    auto *registry = flutter_view_controller->engine();
    RegisterUtilityWindowFactory(registry);
    const HWND child = flutter_view_controller->view()->GetNativeWindow();
    const DWORD_PTR view = reinterpret_cast<DWORD_PTR>(child);
    SetWindowSubclass(GetParent(child), WatchSessionView, 1, view);
    SetWindowSubclass(child, WatchSessionView, 1, view);
    TextureRgbaRendererPluginCApiRegisterWithRegistrar(
        registry->GetRegistrarForPlugin("TextureRgbaRendererPlugin"));
    FlutterGpuTextureRendererPluginCApiRegisterWithRegistrar(
        registry->GetRegistrarForPlugin("FlutterGpuTextureRendererPluginCApi"));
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
    } else if (first_frame_rendered_->load(std::memory_order_relaxed)) {
      // The engine may have generated a frame for the old surface.
      KillTimer(hwnd, kForceRedrawTimerId);
      ForceChildRefresh(hwnd, flutter_controller_->view()->GetNativeWindow());
      flutter_controller_->ForceRedraw();
    } else if (++force_redraw_tries_ > kForceRedrawMaxTries) {
      // Not std::cerr: the runner only attaches a console when started from
      // one or under a debugger (see main.cpp), and this fires on end-user
      // machines. OutputDebugString is readable with DebugView there.
      OutputDebugStringA(
          "rustdesk: Flutter window did not render its first frame, "
          "giving up.\n");
      KillTimer(hwnd, kForceRedrawTimerId);
    } else if (force_redraw_tries_ <= kForceRedrawCheapTries) {
      flutter_controller_->ForceRedraw();
    } else {
      ForceChildRefresh(hwnd, flutter_controller_->view()->GetNativeWindow());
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
