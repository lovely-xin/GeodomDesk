import 'dart:io';

import 'package:path/path.dart' as path;

class DownloadPaths {
  static Future<void> ensureNoLinks(String root, String destination) async {
    if (!path.isWithin(root, destination)) {
      throw FormatException('Invalid download directory: $destination');
    }
    var current = root;
    for (final name in path.split(path.relative(destination, from: root))) {
      current = path.join(current, name);
      if (await FileSystemEntity.type(current, followLinks: false) ==
          FileSystemEntityType.link) {
        throw FormatException('Download directory contains a link: $current');
      }
    }
  }

  static bool validName(String name, {required bool windows}) {
    if (name.isEmpty || name == '.' || name == '..' || name.contains('\x00')) {
      return false;
    }
    if (name.contains('/')) return false;
    return !windows ||
        (!name.contains(RegExp(r'[<>:"\\|?*]')) &&
            !name.endsWith('.') &&
            !name.endsWith(' '));
  }

  static String mapDirectory(
      String sourceRoot, String sourcePath, String targetRoot,
      {required bool sourceWindows, required bool targetWindows}) {
    final source = path.Context(
        style: sourceWindows ? path.Style.windows : path.Style.posix);
    final target = path.Context(
        style: targetWindows ? path.Style.windows : path.Style.posix);
    if (sourcePath.contains('\x00') ||
        source.split(sourcePath).contains('..') ||
        (!source.equals(sourceRoot, sourcePath) &&
            !source.isWithin(sourceRoot, sourcePath))) {
      throw FormatException('Invalid directory: $sourcePath');
    }
    final relative = source.relative(sourcePath, from: sourceRoot);
    if (relative == '.') return targetRoot;
    final names = source.split(relative);
    if (names.any((name) => !validName(name, windows: targetWindows))) {
      throw FormatException('Invalid directory: $sourcePath');
    }
    return target.joinAll([targetRoot, ...names]);
  }
}
