#include <flutter/dart_project.h>
#include <flutter/flutter_view_controller.h>
#include <windows.h>

#include "flutter_window.h"
#include "flutter_runner.h"

int APIENTRY wWinMain(_In_ HINSTANCE instance, _In_opt_ HINSTANCE prev,
                      _In_ wchar_t *command_line, _In_ int show_command) {
  flutter_runner::AttachDebugConsole();
  flutter_runner::ComApartment com;
  flutter::DartProject project(L"data");

  project.set_dart_entrypoint_arguments(flutter_runner::CommandLineArguments());

  FlutterWindow window(project);
  Win32Window::Point origin(10, 10);
  Win32Window::Size size(1050, 710);
  if (!window.Create(L"GeodomLink", origin, size)) {
    return EXIT_FAILURE;
  }
  window.SetQuitOnClose(true);

  return flutter_runner::RunMessageLoop();
}
