#include "utility_window_factory.h"

#include <string>
#include "multi_window_manager.h"

// Built into desktop_multi_window so it uses the same window IDs, callbacks,
// tab routing and ownership as the plugin's createWindow method.
std::int64_t GeodomDeskCreateUtilityWindow(const char* arguments,
                                           std::size_t length) {
  return MultiWindowManager::Instance()->Create(std::string(arguments, length));
}
