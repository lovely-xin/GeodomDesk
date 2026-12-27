#include "flutter_runner.h"

#include <flutter_windows.h>
#include <shellapi.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <iostream>

namespace flutter_runner {
namespace {

std::string Utf8FromUtf16(const wchar_t* value) {
  constexpr DWORD flags = WC_ERR_INVALID_CHARS;
  const int length = WideCharToMultiByte(CP_UTF8, flags, value, -1, nullptr, 0,
                                         nullptr, nullptr);
  if (length <= 1) return {};

  // With input length -1 both calls include the trailing NUL.
  std::string utf8(static_cast<size_t>(length), '\0');
  if (WideCharToMultiByte(CP_UTF8, flags, value, -1, utf8.data(), length,
                          nullptr, nullptr) != length) {
    return {};
  }
  utf8.pop_back();
  return utf8;
}

}  // namespace

void AttachDebugConsole() {
  if (AttachConsole(ATTACH_PARENT_PROCESS) || !IsDebuggerPresent() ||
      !AllocConsole()) {
    return;
  }
  FILE* output = nullptr;
  freopen_s(&output, "CONOUT$", "w", stdout);
  freopen_s(&output, "CONOUT$", "w", stderr);
  std::ios::sync_with_stdio();
  FlutterDesktopResyncOutputStreams();
}

std::vector<std::string> CommandLineArguments() {
  int argc = 0;
  wchar_t** argv = CommandLineToArgvW(GetCommandLineW(), &argc);
  std::vector<std::string> args;
  if (argv) {
    for (int i = 1; i < argc; ++i) {
      args.push_back(Utf8FromUtf16(argv[i]));
    }
    LocalFree(argv);
  }
  return args;
}

int RunMessageLoop() {
  MSG message{};
  BOOL status;
  while ((status = GetMessageW(&message, nullptr, 0, 0)) > 0) {
    TranslateMessage(&message);
    DispatchMessageW(&message);
  }
  if (status == -1) {
    std::cerr << "GetMessage failed (" << GetLastError() << ")\n";
    return EXIT_FAILURE;
  }
  return static_cast<int>(message.wParam);
}

void EnableNonClientScaling(HWND window) {
  using EnableScaling = BOOL(WINAPI*)(HWND);
  const HMODULE user32 = GetModuleHandleW(L"user32.dll");
  if (user32) {
    auto enable = reinterpret_cast<EnableScaling>(
        GetProcAddress(user32, "EnableNonClientDpiScaling"));
    if (enable) enable(window);
  }
}

UINT MonitorDpi(HMONITOR monitor) {
  const UINT dpi = monitor ? FlutterDesktopGetDpiForMonitor(monitor) : 0;
  return dpi ? dpi : 96;
}

RECT FitToWorkArea(HMONITOR monitor, RECT bounds, bool center) {
  MONITORINFO info{};
  info.cbSize = sizeof(info);
  if (!monitor || !GetMonitorInfoW(monitor, &info)) return bounds;

  // Work areas and WM_DPICHANGED rectangles are in physical screen coordinates.
  const auto fit = [center](LONG& first, LONG& last, LONG low, LONG high) {
    const LONG extent = std::min(last - first, high - low);
    if (extent <= 0) return;
    first = center ? low + (high - low - extent) / 2
                   : std::clamp(first, low, high - extent);
    last = first + extent;
  };
  const auto& work = info.rcWork;
  fit(bounds.left, bounds.right, work.left, work.right);
  fit(bounds.top, bounds.bottom, work.top, work.bottom);
  return bounds;
}

}  // namespace flutter_runner
