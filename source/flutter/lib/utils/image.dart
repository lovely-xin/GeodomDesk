import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/widgets.dart';

import 'package:flutter_hbb/common.dart';

Future<ui.Image?> decodeImageFromPixels(
  Uint8List pixels,
  int width,
  int height,
  ui.PixelFormat format, {
  int? rowBytes,
  int? targetWidth,
  int? targetHeight,
  bool allowUpscaling = true,
}) async {
  if (targetWidth != null) {
    assert(allowUpscaling || targetWidth <= width);
    if (!(allowUpscaling || targetWidth <= width)) {
      print("not allow upscaling but targetWidth > width");
      return null;
    }
  }
  if (targetHeight != null) {
    assert(allowUpscaling || targetHeight <= height);
    if (!(allowUpscaling || targetHeight <= height)) {
      print("not allow upscaling but targetHeight > height");
      return null;
    }
  }

  final ui.ImmutableBuffer buffer;
  try {
    buffer = await ui.ImmutableBuffer.fromUint8List(pixels);
  } catch (e) {
    return null;
  }

  final ui.ImageDescriptor descriptor;
  try {
    descriptor = ui.ImageDescriptor.raw(
      buffer,
      width: width,
      height: height,
      rowBytes: rowBytes,
      pixelFormat: format,
    );
    if (!allowUpscaling) {
      if (targetWidth != null && targetWidth > descriptor.width) {
        targetWidth = descriptor.width;
      }
      if (targetHeight != null && targetHeight > descriptor.height) {
        targetHeight = descriptor.height;
      }
    }
  } catch (e) {
    print("ImageDescriptor.raw failed: $e");
    buffer.dispose();
    return null;
  }

  final ui.Codec codec;
  try {
    codec = await descriptor.instantiateCodec(
      targetWidth: targetWidth,
      targetHeight: targetHeight,
    );
  } catch (e) {
    print("instantiateCodec failed: $e");
    buffer.dispose();
    descriptor.dispose();
    return null;
  }

  final ui.FrameInfo frameInfo;
  try {
    frameInfo = await codec.getNextFrame();
  } catch (e) {
    print("getNextFrame failed: $e");
    codec.dispose();
    buffer.dispose();
    descriptor.dispose();
    return null;
  }

  codec.dispose();
  buffer.dispose();
  descriptor.dispose();
  return frameInfo.image;
}

bool isNativePixelScale(double scale, double devicePixelRatio) =>
    (scale * devicePixelRatio - 1.0).abs() <= 0.001;

class ImagePainter extends CustomPainter {
  ImagePainter({
    this.image,
    this.frames,
    required this.x,
    required this.y,
    required this.scale,
    this.devicePixelRatio,
  })  : assert(image == null || frames == null),
        super(repaint: frames);

  // Cursors use a single image. For video, fetch the newest frame at paint
  // time so decoding never rebuilds the pointer, scrollbars or canvas layout.
  final ui.Image? image;
  final ValueListenable<ui.Image?>? frames;
  final double? devicePixelRatio;
  final double x;
  final double y;
  final double scale;

  FilterQuality get filterQuality {
    // On web medium filtering can drop frames below half scale.
    if (isWeb) return FilterQuality.high;
    final ratio = devicePixelRatio ?? 1.0;
    if (isNativePixelScale(scale, ratio)) return FilterQuality.none;
    final pixelScale = scale * ratio;
    if (pixelScale < 1) return FilterQuality.medium;
    return pixelScale > 10 ? FilterQuality.high : FilterQuality.low;
  }

  @override
  void paint(Canvas canvas, Size size) {
    final frame = frames?.value ?? image;
    if (frame == null || !x.isFinite || !y.isFinite ||
        !scale.isFinite || scale <= 0) {
      return;
    }
    canvas.scale(scale, scale);
    final paint = Paint()..filterQuality = filterQuality;
    final offset = devicePixelRatio == null
        ? Offset(x.toInt().toDouble(), y.toInt().toDouble())
        : Offset(x, y);
    canvas.drawImage(frame, offset, paint);
  }

  @override
  bool shouldRepaint(ImagePainter oldDelegate) =>
      !identical(image, oldDelegate.image) ||
      !identical(frames, oldDelegate.frames) ||
      x != oldDelegate.x ||
      y != oldDelegate.y ||
      scale != oldDelegate.scale ||
      devicePixelRatio != oldDelegate.devicePixelRatio;
}
