#pragma once

#include <cstddef>
#include <cstdint>

#ifdef FLUTTER_PLUGIN_IMPL
#define GEODOM_WINDOW_API __declspec(dllexport)
#else
#define GEODOM_WINDOW_API __declspec(dllimport)
#endif

extern "C" GEODOM_WINDOW_API std::int64_t GeodomDeskCreateUtilityWindow(
    const char* arguments, std::size_t length);
