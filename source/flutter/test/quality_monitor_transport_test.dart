import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/utils/image.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-0000-0000-000000000000');

class _FakeFFI implements FFI {
  @override
  UuidValue get sessionId => _sessionId;

  @override
  late final FfiModel ffiModel = FfiModel(WeakReference(this));

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

void main() {
  test('the quality monitor names the WebRTC transport only on web', () {
    final ffi = _FakeFFI();
    ffi.ffiModel.cachedPeerData.streamType = 'WebRTC';
    final model = QualityMonitorModel(WeakReference(ffi));
    // Off the web the session tab's tooltip already names the transport.
    expect(isWeb, isFalse);
    expect(model.webrtcTransport, isNull);
  });

  test('viewport keeps native pixels at 125% and 150% DPI', () {
    final ffi = _FakeFFI();
    final canvas = CanvasModel(WeakReference(ffi));
    const logicalSize = Size(1280, 720);

    for (final dpr in <double>[1.25, 1.5]) {
      canvas.setDesktopViewport(logicalSize, dpr);
      final size = canvas.getSize();
      expect(size, logicalSize);

      final original = ViewStyle(
        style: kRemoteViewStyleOriginal,
        width: size.width,
        height: size.height,
        displayWidth: 3840,
        displayHeight: 2160,
      );
      expect(original.scaleForDevicePixelRatio(dpr) * dpr, closeTo(1, 1e-9));

      final adaptive = ViewStyle(
        style: kRemoteViewStyleAdaptive,
        width: size.width,
        height: size.height,
        displayWidth: 3840,
        displayHeight: 2160,
      );
      expect(adaptive.scaleForDevicePixelRatio(dpr) * 2160, size.height);
    }

    canvas.dispose();
  });

  test('native-size rendering keeps a thin line at its physical pixel',
      () async {
    const dpr = 1.25;
    const scale = 1.0 / dpr;
    const pixel = 3;
    final source = ui.PictureRecorder();
    ui.Canvas(source).drawColor(const Color(0xffff0000), BlendMode.src);
    final sourcePicture = source.endRecording();
    final image = await sourcePicture.toImage(1, 1);

    final output = ui.PictureRecorder();
    final canvas = ui.Canvas(output)..scale(dpr);
    ImagePainter(
      image: image,
      x: pixel / dpr / scale,
      y: 0,
      scale: scale,
      devicePixelRatio: dpr,
    ).paint(canvas, const Size(8, 1));
    final outputPicture = output.endRecording();
    final result = await outputPicture.toImage(8, 1);
    final pixels = (await result.toByteData())!;

    expect(pixels.getUint32((pixel - 1) * 4), 0);
    expect(pixels.getUint32(pixel * 4), 0xff0000ff);
    expect(pixels.getUint32((pixel + 1) * 4), 0);

    result.dispose();
    outputPicture.dispose();
    image.dispose();
    sourcePicture.dispose();
  });

  test('resolution follows the decoded frame for the selected display', () {
    final ffi = _FakeFFI();
    final model = QualityMonitorModel(WeakReference(ffi));
    final peer = ffi.ffiModel.pi;
    expect(model.videoResolution, isNull);

    model.updateQualityStatus({
      'frame_sizes': '{"0":[3840,2160],"1":[1920,1080]}',
      'chroma': '4:4:4',
    });
    expect(model.videoResolution, '3840×2160');
    expect(model.data.chroma, '4:4:4');

    model.updateQualityStatus({'delay': '35', 'frame_sizes': ''});
    expect(model.videoResolution, '3840×2160');

    peer.currentDisplay = 1;
    expect(model.videoResolution, '1920×1080');

    model.setConnectionDiagnostics({'round': '1', 'transport': 'TCP'});
    expect(model.videoResolution, isNull);
    model.updateQualityStatus({'frame_sizes': '{"1":[1280,720]}'});
    expect(model.videoResolution, '1280×720');
    model.updateQualityStatus({'frame_sizes': '{}'});
    expect(model.videoResolution, isNull);

    model.dispose();
  });
}
