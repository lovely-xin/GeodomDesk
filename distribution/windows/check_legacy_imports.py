"""Check mandatory PE imports of the compatibility installer and startup DLL graph."""

import argparse
from pathlib import Path


# These APIs are safe behind a run-time OS check and GetProcAddress, but a
# regular import is resolved by the OS loader before that check can run.
NEW_DLLS = {
    "dcomp.dll", "shcore.dll", "api-ms-win-core-path-l1-1-0.dll",
    "api-ms-win-core-synch-l1-2-0.dll", "api-ms-win-core-winrt-l1-1-0.dll",
}
NEW_APIS = {
    "WaitOnAddress", "WakeByAddressAll", "WakeByAddressSingle", "ProcessPrng",
    "GetSystemTimePreciseAsFileTime", "GetDpiForWindow", "GetDpiForMonitor",
    "SetThreadDescription", "SetThreadDpiAwarenessContext", "GetSystemMetricsForDpi",
    "AdjustWindowRectExForDpi", "CreateDXGIFactory2", "CreateFile2",
    "CreatePseudoConsole", "ResizePseudoConsole", "ClosePseudoConsole",
}
ROOTS = ("geodomdesk.exe", "geodomdesk-cli.exe", "librustdesk.dll", "flutter_windows.dll")


def startup_imports(path):
    import pefile

    with pefile.PE(str(path), fast_load=True) as image:
        header = image.OPTIONAL_HEADER
        if image.FILE_HEADER.Machine != 0x8664 or header.Magic != 0x20B:
            raise ValueError(f"{path.name}: expected x64 PE32+")
        if (header.MajorSubsystemVersion, header.MinorSubsystemVersion) > (6, 1):
            raise ValueError(f"{path.name}: subsystem newer than Windows 7 SP1")
        # Delay-load entries do not block startup and are intentionally excluded.
        image.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY["IMAGE_DIRECTORY_ENTRY_IMPORT"]])
        if not getattr(image, "DIRECTORY_ENTRY_IMPORT", None):
            raise ValueError(f"{path.name}: missing or unreadable import table")
        return [(entry.dll.decode("ascii").lower(),
                 {symbol.name.decode("ascii") for symbol in entry.imports if symbol.name})
                for entry in image.DIRECTORY_ENTRY_IMPORT]


def check(package, bundle):
    files = {p.name.lower(): p for p in bundle.iterdir()
             if p.is_file() and p.suffix.lower() in (".dll", ".exe")}
    missing = set(ROOTS).difference(files)
    if missing:
        raise ValueError(f"Missing startup files: {sorted(missing)}")
    queue = [package, *(files[name] for name in ROOTS)]
    checked = set()
    errors = []
    while queue:
        path = queue.pop()
        if path in checked:
            continue
        checked.add(path)
        for dependency, symbols in startup_imports(path):
            if dependency in NEW_DLLS:
                errors.append(f"{path.name} -> {dependency}")
            for symbol in sorted(NEW_APIS.intersection(symbols)):
                errors.append(f"{path.name} -> {dependency}!{symbol}")
            if dependency in files:
                queue.append(files[dependency])
    if errors:
        raise ValueError("Incompatible Windows 7 / Server 2008 R2 imports:\n" + "\n".join(errors))
    return sorted(checked)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("bundle", type=Path)
    args = parser.parse_args()
    for binary in check(args.installer, args.bundle):
        print("Legacy startup imports checked:", binary)
