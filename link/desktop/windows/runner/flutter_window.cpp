#include "flutter_window.h"

#include <optional>
#include <string_view>

#include "flutter/generated_plugin_registrant.h"

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() { Destroy(); }

bool FlutterWindow::OnCreate() {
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
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  if (flutter_controller_ && flutter_controller_->engine()) {
    // The engine counts hidden top-level helper windows as well. Our only
    // workspace must always get the opportunity to confirm exit and stop the
    // native core, regardless of the number of IME or graphics helper windows.
    if (message == WM_CLOSE) {
      if (exit_state_ == ExitState::approved) {
        return ::DefWindowProc(hwnd, message, wparam, lparam);
      }
      if (exit_state_ == ExitState::idle) {
        exit_state_ = ExitState::waiting;
        static constexpr char request[] = "close";
        flutter_controller_->engine()->messenger()->Send(
            "geodomlink/window", reinterpret_cast<const uint8_t*>(request),
            sizeof(request) - 1, [this, hwnd](const uint8_t* data, size_t size) {
              if (GetHandle() != hwnd) {
                return;
              }
              exit_state_ = ExitState::idle;
              if (data && std::string_view(reinterpret_cast<const char*>(data),
                                           size) == "exit") {
                // Destroy the controller outside of this engine callback.
                exit_state_ = ExitState::approved;
                ::PostMessage(hwnd, WM_CLOSE, 0, 0);
              }
            });
      }
      return 0;
    }
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
    if (message == WM_FONTCHANGE) {
      flutter_controller_->engine()->ReloadSystemFonts();
    }
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}
