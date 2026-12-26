import 'dart:ui' as ui;

import '../consts.dart';

/// Last painted image per monitor for Windows views without external textures.
class SoftwareFrames {
  final _images = <int, ui.Image>{};
  // A screen can rotate, reconnect or switch away and back to exactly
  // the same dimensions while its asynchronous image decode is pending.
  final _epochs = <int, Object>{};

  Object epoch(int display) => _epochs.putIfAbsent(display, Object.new);

  bool isCurrent(int display, Object token) => identical(_epochs[display], token);

  void invalidatePending([int? display]) {
    if (display == null) {
      _epochs.clear();
    } else {
      _epochs.remove(display);
    }
  }

  bool get isEmpty => _images.isEmpty;
  ui.Image? operator [](int display) => _images[display];

  void replace(int display, ui.Image frame) {
    _images[display]?.dispose();
    _images[display] = frame;
  }

  void retain(int current, int count) {
    _epochs.removeWhere((index, _) =>
        index >= count || (current != kAllDisplayValue && current != index));
    _images.removeWhere((index, image) {
      if (index < count &&
          (current == kAllDisplayValue || current == index)) {
        return false;
      }
      image.dispose();
      return true;
    });
  }

  void clear() {
    invalidatePending();
    for (final frame in _images.values) {
      frame.dispose();
    }
    _images.clear();
  }
}
