import 'dart:typed_data';
import 'dart:ui' as ui;

import '../consts.dart';
import '../utils/image.dart' as img;

/// Last painted image per monitor for Windows views without external textures.
class SoftwareFrames {
  final _images = <int, ui.Image>{};
  int _generation = 0;

  int get generation => _generation;
  bool get isEmpty => _images.isEmpty;
  ui.Image? operator [](int display) => _images[display];

  Future<ui.Image?> decode(Uint8List pixels, ui.Rect rect) async {
    final width = rect.width.toInt();
    final height = rect.height.toInt();
    if (width <= 0 || height <= 0 || pixels.length != width * height * 4) {
      return null;
    }
    return img.decodeImageFromPixels(
        pixels, width, height, ui.PixelFormat.rgba8888);
  }

  void replace(int display, ui.Image frame) {
    _images[display]?.dispose();
    _images[display] = frame;
  }

  void retain(int current, int count) {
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
    _generation++;
    for (final frame in _images.values) {
      frame.dispose();
    }
    _images.clear();
  }
}
