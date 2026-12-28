#ifndef GEODOM_FLUTTER_RUNNER_H_
#define GEODOM_FLUTTER_RUNNER_H_

#include <windows.h>
#include <objbase.h>

#include <string>
#include <vector>

namespace flutter_runner {

// Keep COM alive until all Flutter controllers and plugins have shut down.
class ComApartment {
 public:
  ComApartment() = default;
  ComApartment(const ComApartment&) = delete;
  ComApartment& operator=(const ComApartment&) = delete;
  ~ComApartment() {
    if (SUCCEEDED(result_)) CoUninitialize();
  }

 private:
  const HRESULT result_ = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
};

void AttachDebugConsole();
std::vector<std::string> CommandLineArguments();
int RunMessageLoop();

void EnableNonClientScaling(HWND window);
UINT MonitorDpi(HMONITOR monitor);
RECT FitToWorkArea(HMONITOR monitor, RECT bounds, bool center = false);

}  // namespace flutter_runner

#endif  // GEODOM_FLUTTER_RUNNER_H_
