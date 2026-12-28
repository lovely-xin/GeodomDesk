#include "win32_window.h"

#include <flutter_windows.h>
#include <shobjidl_core.h>

#include "flutter_runner.h"
#include "resource.h"

#include <cstdlib> // for getenv and _putenv
#include <cstring> // for strcmp
#include <string> // for std::wstring

namespace {

constexpr const wchar_t kWindowClassName[] = L"GEODOMDESK_RUNNER_WIN32_WINDOW";

// The number of Win32Window objects that currently exist.
static int g_active_window_count = 0;

// Static variable to hold the custom icon (needs cleanup on exit)
static HICON g_custom_icon_ = nullptr;

// Try to load icon from data\flutter_assets\assets\icon.ico if it exists.
// Returns nullptr if the file doesn't exist or can't be loaded.
HICON LoadCustomIcon() {
  if (g_custom_icon_ != nullptr) {
    return g_custom_icon_;
  }
  wchar_t exe_path[MAX_PATH];
  const DWORD length = GetModuleFileNameW(nullptr, exe_path, MAX_PATH);
  if (length == 0 || length >= MAX_PATH) {
    return nullptr;
  }

  std::wstring icon_path = exe_path;
  size_t last_slash = icon_path.find_last_of(L"\\/");
  if (last_slash == std::wstring::npos) {
    return nullptr;
  }

  icon_path = icon_path.substr(0, last_slash + 1);
  icon_path += L"data\\flutter_assets\\assets\\icon.ico";

  // Check file attributes - reject if missing, directory, or reparse point (symlink/junction)
  DWORD file_attr = GetFileAttributesW(icon_path.c_str());
  if (file_attr == INVALID_FILE_ATTRIBUTES ||
      (file_attr & FILE_ATTRIBUTE_DIRECTORY) ||
      (file_attr & FILE_ATTRIBUTE_REPARSE_POINT)) {
    return nullptr;
  }

  g_custom_icon_ = (HICON)LoadImageW(
      nullptr, icon_path.c_str(), IMAGE_ICON, 0, 0,
      LR_LOADFROMFILE | LR_DEFAULTSIZE);
  return g_custom_icon_;
}

}  // namespace

// Manages the Win32Window's window class registration.
class WindowClassRegistrar {
 public:
  ~WindowClassRegistrar() = default;

  // Returns the singleton registrar instance.
  static WindowClassRegistrar* GetInstance() {
    static WindowClassRegistrar registrar;
    return &registrar;
  }

  // Returns the name of the window class, registering the class if it hasn't
  // previously been registered.
  const wchar_t* GetWindowClass();

  // Unregisters the window class. Should only be called if there are no
  // instances of the window.
  void UnregisterWindowClass();

 private:
  WindowClassRegistrar() = default;

  bool class_registered_ = false;
};

const wchar_t* WindowClassRegistrar::GetWindowClass() {
  if (!class_registered_) {
    WNDCLASS window_class{};
    window_class.hCursor = LoadCursor(nullptr, IDC_ARROW);
    window_class.lpszClassName = kWindowClassName;
    window_class.style = CS_HREDRAW | CS_VREDRAW;
    window_class.cbClsExtra = 0;
    window_class.cbWndExtra = 0;
    window_class.hInstance = GetModuleHandle(nullptr);

    // Try to load icon from data\flutter_assets\assets\icon.ico if it exists
    HICON custom_icon = LoadCustomIcon();
    if (custom_icon != nullptr) {
      window_class.hIcon = custom_icon;
    } else {
      window_class.hIcon =
          LoadIcon(window_class.hInstance, MAKEINTRESOURCE(IDI_APP_ICON));
    }

    window_class.hbrBackground = 0;
    window_class.lpszMenuName = nullptr;
    window_class.lpfnWndProc = Win32Window::WndProc;
    if (!RegisterClass(&window_class)) return nullptr;
    class_registered_ = true;
  }
  return kWindowClassName;
}

void WindowClassRegistrar::UnregisterWindowClass() {
  if (class_registered_ &&
      !UnregisterClass(kWindowClassName, GetModuleHandle(nullptr))) {
    return;
  }
  class_registered_ = false;

  // Clean up the custom icon if it was loaded
  if (g_custom_icon_ != nullptr) {
    DestroyIcon(g_custom_icon_);
    g_custom_icon_ = nullptr;
  }
}

Win32Window::Win32Window() {
  ++g_active_window_count;
}

Win32Window::~Win32Window() {
  --g_active_window_count;
  Destroy();
}

bool Win32Window::CreateAndShow(const std::wstring& title,
                                const Point& origin,
                                const Size& size, bool showOnTaskBar) {
  Destroy();

  const wchar_t* window_class =
      WindowClassRegistrar::GetInstance()->GetWindowClass();

  if (!window_class) return false;
  const POINT target{static_cast<LONG>(origin.x), static_cast<LONG>(origin.y)};
  HMONITOR monitor = MonitorFromPoint(target, MONITOR_DEFAULTTONEAREST);
  const UINT dpi = flutter_runner::MonitorDpi(monitor);
  const LONG x = MulDiv(origin.x, dpi, 96);
  const LONG y = MulDiv(origin.y, dpi, 96);
  const RECT bounds = flutter_runner::FitToWorkArea(
      monitor, {x, y, x + MulDiv(size.width, dpi, 96),
                y + MulDiv(size.height, dpi, 96)});
  HWND window = CreateWindow(
      window_class, title.c_str(), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
      bounds.left, bounds.top, bounds.right - bounds.left,
      bounds.bottom - bounds.top, nullptr, nullptr, GetModuleHandle(nullptr), this);
  if (!window) {
    return false;
  }

  icons_.Update(window, dpi);

  if (!showOnTaskBar) {
    // An approval window must still open when Explorer is unavailable.
    ITaskbarList* taskbar = nullptr;
    if (SUCCEEDED(CoCreateInstance(CLSID_TaskbarList, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_PPV_ARGS(&taskbar)))) {
      if (SUCCEEDED(taskbar->HrInit())) taskbar->DeleteTab(window);
      taskbar->Release();
    }
  }
  return OnCreate();
}

static void trySetWindowForeground(HWND window) {
    char* value = nullptr;
    size_t size = 0;
    if (_dupenv_s(&value, &size, "SET_FOREGROUND_WINDOW") == 0 && value) {
    if (strcmp(value, "1") == 0) {
      _putenv_s("SET_FOREGROUND_WINDOW", "");
      SetForegroundWindow(window);
    }
    free(value);
  }
}

// static
LRESULT CALLBACK Win32Window::WndProc(HWND const window,
                                      UINT const message,
                                      WPARAM const wparam,
                                      LPARAM const lparam) noexcept {
  if (message == WM_NCCREATE) {
    auto window_struct = reinterpret_cast<CREATESTRUCT*>(lparam);
    SetWindowLongPtr(window, GWLP_USERDATA,
                     reinterpret_cast<LONG_PTR>(window_struct->lpCreateParams));

    auto that = static_cast<Win32Window*>(window_struct->lpCreateParams);
    flutter_runner::EnableNonClientScaling(window);
    that->window_handle_ = window;
    trySetWindowForeground(window);
  } else if (Win32Window* that = GetThisFromHandle(window)) {
    return that->MessageHandler(window, message, wparam, lparam);
  }

  return DefWindowProc(window, message, wparam, lparam);
}

LRESULT
Win32Window::MessageHandler(HWND hwnd,
                            UINT const message,
                            WPARAM const wparam,
                            LPARAM const lparam) noexcept {
  switch (message) {
    case WM_DESTROY:
      window_handle_ = nullptr;
      child_content_ = nullptr;
      OnDestroy();
      if (quit_on_close_) {
        PostQuitMessage(0);
      }
      return 0;

    case WM_DPICHANGED: {
      icons_.Update(hwnd, HIWORD(wparam));
      RECT next = *reinterpret_cast<const RECT*>(lparam);
      if (!IsZoomed(hwnd) && !IsIconic(hwnd)) {
        next = flutter_runner::FitToWorkArea(
            MonitorFromRect(&next, MONITOR_DEFAULTTONEAREST), next);
      }
      SetWindowPos(hwnd, nullptr, next.left, next.top, next.right - next.left,
                   next.bottom - next.top, SWP_NOZORDER | SWP_NOACTIVATE);
      return 0;
    }
    case WM_SIZE: {
      // Preserve the last usable surface until the next non-empty resize.
      if (wparam == SIZE_MINIMIZED || !child_content_) return 0;
      RECT rect = GetClientArea();
      if (!IsRectEmpty(&rect)) {
        MoveWindow(child_content_, rect.left, rect.top, rect.right - rect.left,
                   rect.bottom - rect.top, TRUE);
      }
      return 0;
    }

    case WM_ACTIVATE:
      if (LOWORD(wparam) != WA_INACTIVE && !HIWORD(wparam) &&
          child_content_ != nullptr) {
        SetFocus(child_content_);
      }
      return 0;
  }

  return DefWindowProc(hwnd, message, wparam, lparam);
}

void Win32Window::Destroy() {
  if (window_handle_) DestroyWindow(window_handle_);
  if (g_active_window_count == 0) {
    WindowClassRegistrar::GetInstance()->UnregisterWindowClass();
  }
}

Win32Window* Win32Window::GetThisFromHandle(HWND const window) noexcept {
  return reinterpret_cast<Win32Window*>(
      GetWindowLongPtr(window, GWLP_USERDATA));
}

void Win32Window::SetChildContent(HWND content) {
  child_content_ = content;
  SetParent(content, window_handle_);
  RECT frame = GetClientArea();

  MoveWindow(content, frame.left, frame.top, frame.right - frame.left,
             frame.bottom - frame.top, true);

  // Attaching a Flutter view must not activate its hidden host. In particular,
  // the manager does not know whether an approval is needed at this point.
  if (IsWindowVisible(window_handle_) && GetActiveWindow() == window_handle_ &&
      !IsIconic(window_handle_)) {
    SetFocus(child_content_);
  }
}

RECT Win32Window::GetClientArea() {
  RECT frame{};
  GetClientRect(window_handle_, &frame);
  return frame;
}

HWND Win32Window::GetHandle() {
  return window_handle_;
}

void Win32Window::SetQuitOnClose(bool quit_on_close) {
  quit_on_close_ = quit_on_close;
}

bool Win32Window::OnCreate() {
  // No-op; provided for subclasses.
  return true;
}

void Win32Window::OnDestroy() {
  // No-op; provided for subclasses.
}

const wchar_t* getWindowClassName() {
  return kWindowClassName;
}
