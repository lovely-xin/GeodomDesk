#include <dlfcn.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include "my_application.h"

#define RUSTDESK_LIB_PATH "librustdesk.so"
typedef bool (*RustDeskCoreMain)();
bool gIsConnectionManager = false;

void print_help_install_pkg(const char* so);

// The bundle keeps the core library at lib/librustdesk.so next to the
// executable. Resolve that path explicitly instead of relying on the
// runner's RPATH, which repackaged installs may strip.
// https://github.com/rustdesk/rustdesk/discussions/14407
static void* dlopen_bundled_lib() {
  char exe_path[PATH_MAX];
  ssize_t len = readlink("/proc/self/exe", exe_path, sizeof(exe_path) - 1);
  if (len <= 0 || len >= (ssize_t)(sizeof(exe_path) - 1)) return nullptr;
  exe_path[len] = '\0';
  char* last_slash = strrchr(exe_path, '/');
  if (last_slash == nullptr) return nullptr;
  *last_slash = '\0';
  char lib_path[PATH_MAX + sizeof("/lib/" RUSTDESK_LIB_PATH)];
  snprintf(lib_path, sizeof(lib_path), "%s/lib/%s", exe_path, RUSTDESK_LIB_PATH);
  if (access(lib_path, F_OK) != 0) return nullptr;
  void* librustdesk = dlopen(lib_path, RTLD_LAZY);
  if (!librustdesk) {
    char* error = dlerror();
    if (error != nullptr) {
      fprintf(stderr, "Failed to load \"%s\": %s\n", lib_path, error);
    }
  }
  return librustdesk;
}

int main(int argc, char** argv) {
  void* librustdesk = dlopen_bundled_lib();
  if (!librustdesk) {
    librustdesk = dlopen(RUSTDESK_LIB_PATH, RTLD_LAZY);
  }
  if (!librustdesk) {
    fprintf(stderr, "Failed to load librustdesk.so\n");
    if (const char* error = dlerror()) {
      fprintf(stderr, "%s\n", error);
      const char* missing = strstr(error, ": cannot open shared object file: No such file or directory");
      if (missing) {
        g_autofree char* so = g_strndup(error, missing - error);
        print_help_install_pkg(so);
      }
    }
    return 1;
  }
  dlerror();
  auto core_main = reinterpret_cast<RustDeskCoreMain>(
      dlsym(librustdesk, "rustdesk_core_main"));
  if (const char* error = dlerror()) {
    fprintf(stderr, "Program entry rustdesk_core_main is not found: %s\n", error);
    return 1;
  }
  if (!core_main()) return 0;

  for (int i = 0; i < argc; i++) {
    if (strcmp(argv[i], "--cm") == 0) {
      gIsConnectionManager = true;
    }
  }
  g_autoptr(MyApplication) app = my_application_new();
  return g_application_run(G_APPLICATION(app), argc, argv);
}

typedef struct {
  const char* mgr;
  const char* search;
} PkgMgrSearch;

const PkgMgrSearch g_mgrs[] = {
  {
    "apt",
    "apt-file search",
  },
  {
    "dnf",
    "dnf provides",
  },
  {
    "yum",
    "yum provides",
  },
  {
    "zypper",
    "zypper wp",
  },
  {
    "pacman",
    "pacman -Qo",
  },
  {
    NULL,
    NULL,
  },
};

static bool is_command_exists(const char* command) {
  g_autofree gchar* path = g_find_program_in_path(command);
  return path != nullptr;
}

// We do not automatically search pkg 
// as the search process can be time consuming and update may be required.
void print_help_install_pkg(const char* so)
{
  if (strcmp(so, "libnsl.so.1") == 0) {
    const char* mgr[] = {"yum", "dnf", NULL};
    const char** m = mgr;
    while (*m != NULL) {
      if (is_command_exists(*m)) {
        fprintf(stderr, "Please run \"%s install libnsl\" to install the required package.\n", *m);
        return;
      }
      m++;
    }
  }

  const PkgMgrSearch *mgr_search = g_mgrs;
  while (mgr_search->mgr != NULL) {
      if (is_command_exists(mgr_search->mgr) == 1) {
        fprintf(stderr, "Please run \"%s %s\" to search and install the pkg.\n", mgr_search->search, so);
        break;
      }
      mgr_search++;
  }
}
