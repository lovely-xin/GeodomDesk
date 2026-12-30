import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/terminal_tab_page.dart'
    show hasOpenTerminalSibling;
import 'package:flutter_hbb/mobile/widgets/remote_orientation.dart';
import 'package:flutter_hbb/models/input_model.dart';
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
  testWidgets('the button and countdown share a single reconnect attempt',
      (tester) async {
    final retry = SessionRetry();
    var calls = 0;
    final press = retry.schedule(() => calls++);
    await tester.pump(const Duration(milliseconds: 999));
    expect(calls, 0);
    press();
    press();
    expect(calls, 1);
    await tester.pump(const Duration(seconds: 1));
    expect(calls, 1);
    final latePress = retry.schedule(() => calls++);
    await tester.pump(const Duration(seconds: 2));
    expect(calls, 2);
    latePress();
    expect(calls, 2);
  });

  testWidgets('replacing or closing a dialog cancels only its own retry',
      (tester) async {
    final a = SessionRetry();
    final b = SessionRetry();
    final calls = <int>[];
    final first = a.schedule(() => calls.add(1));
    final second = a.schedule(() => calls.add(2));
    b.schedule(() => calls.add(3));
    first();
    await tester.pump(const Duration(seconds: 1));
    expect(calls, [3]);
    a.cancel(reset: true);
    final fresh = a.schedule(() => calls.add(4));
    second();
    await tester.pump(const Duration(milliseconds: 999));
    expect(calls, [3]);
    await tester.pump(const Duration(milliseconds: 1));
    fresh();
    expect(calls, [3, 4]);
  });

  testWidgets('a new approval waits for a click, never a countdown',
      (tester) async {
    final retry = SessionRetry();
    final calls = <String>[];
    final old = retry.schedule(() => calls.add('old'));
    retry.cancel(reset: true);
    final press = retry.schedule(() => calls.add('clicked'), automatic: false);
    old();
    await tester.pump(const Duration(minutes: 1));
    expect(calls, isEmpty);
    expect(retry.seconds, 1);
    press();
    press();
    expect(calls, ['clicked']);
    final stale = retry.schedule(() => calls.add('stale'), automatic: false);
    retry.schedule(() => calls.add('next'));
    stale();
    await tester.pump(const Duration(seconds: 1));
    expect(calls, ['clicked', 'next']);
  });

  testWidgets('automatic retry is bounded and a healthy session resets it',
      (tester) async {
    final retry = SessionRetry();
    var calls = 0;
    for (final wait in [1, 2, 4, 8, 16, 30, 30]) {
      expect(retry.seconds, wait);
      final previous = calls;
      retry.schedule(() => calls++);
      await tester.pump(Duration(milliseconds: 1000 * wait - 1));
      expect(calls, previous);
      await tester.pump(const Duration(milliseconds: 1));
      expect(calls, previous + 1);
    }
    retry.schedule(() => calls++);
    retry.cancel(reset: true);
    await tester.pump(const Duration(minutes: 1));
    expect(calls, 7);
    expect(retry.seconds, 1);
  });

  test('persistent terminals count only open tabs on the same peer', () {
    const keys = ['node_1_2', 'node_1_3', 'node_11_2', 'node_1_', 'node_1_x'];
    final closing = {'node_1_2'};
    expect(hasOpenTerminalSibling('node_1', keys, closing), isTrue);
    closing.add('node_1_3');
    expect(hasOpenTerminalSibling('node_1', keys, closing), isFalse);
    expect(hasOpenTerminalSibling('node', keys, closing), isFalse);
    expect(hasOpenTerminalSibling('node_11', keys, closing), isTrue);
  });

  test('the quality monitor names the WebRTC transport only on web', () {
    final ffi = _FakeFFI();
    ffi.ffiModel.cachedPeerData.streamType = 'WebRTC';
    final model = QualityMonitorModel(WeakReference(ffi));
    // Off the web the session tab's tooltip already names the transport.
    expect(isWeb, isFalse);
    expect(model.webrtcTransport, isNull);
  });

  test('viewport keeps native pixels from 100% to 200% DPI', () {
    final ffi = _FakeFFI();
    final canvas = CanvasModel(WeakReference(ffi));
    const logicalSize = Size(1280, 720);

    for (final dpr in <double>[1, 1.25, 1.5, 2]) {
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

  testWidgets('a rotation settles once and never runs after leaving the page',
      (tester) async {
    final rotation = RemoteOrientation();
    final events = <Orientation>[];
    void layout(Orientation value) =>
        rotation.update(value, () => events.add(value));
    layout(Orientation.portrait);
    await tester.pump(const Duration(milliseconds: 100));
    layout(Orientation.landscape);
    await tester.pump(const Duration(milliseconds: 120));
    expect(events, isEmpty);
    layout(Orientation.landscape);
    await tester.pump(const Duration(milliseconds: 90));
    expect(events, [Orientation.landscape]);
    layout(Orientation.portrait);
    rotation.dispose();
    await tester.pump(const Duration(milliseconds: 300));
    expect(events, [Orientation.landscape]);
  });

  test('physical pixel sampling follows zoom and device scale', () {
    ImagePainter painter(double scale, double dpr, {double x = 0}) =>
        ImagePainter(
            image: null, x: x, y: 0, scale: scale, devicePixelRatio: dpr);

    for (final dpr in [1.0, 1.25, 1.5, 2.0, 3.0]) {
      final native = painter(1 / dpr, dpr);
      expect(native.filterQuality, FilterQuality.none);
      expect(painter(0.5 / dpr, dpr).filterQuality, FilterQuality.medium);
      expect(painter(2 / dpr, dpr).filterQuality, FilterQuality.low);
      expect(painter(1 / dpr, dpr).shouldRepaint(native), isFalse);
      expect(painter(1 / dpr, dpr, x: 0.5).shouldRepaint(native), isTrue);
      expect(painter(1 / dpr, dpr + 0.5).shouldRepaint(native), isTrue);
      expect(painter(2 / dpr, dpr).shouldRepaint(native), isTrue);
    }
  });

  test('touch routing uses both axes at the window scale', () {
    const wide = Rect.fromLTWH(80, 40, 1200, 600);
    const tall = Rect.fromLTWH(80, 40, 600, 1200);
    for (final dpr in [1.0, 1.5, 2.0]) {
      final point = Offset(500 / dpr, 900 / dpr);
      expect(InputModel.windowContainsPoint(wide, point, dpr), isFalse);
      expect(InputModel.windowContainsPoint(tall, point, dpr), isTrue);
      expect(InputModel.windowContainsPoint(tall, const Offset(-1, 0), dpr),
          isFalse);
    }
  });

  test('idle video retains measured delay and reconnect clears old stats', () {
    final ffi = _FakeFFI();
    final model = QualityMonitorModel(WeakReference(ffi));
    model.setConnectionDiagnostics({'round': '1', 'transport': 'TCP'});
    model.updateQualityStatus({'delay': '43', 'fps': '{"0":0}'});
    expect(model.data.fps, '0');
    expect(model.data.delayText, '43 ms');
    model.updateQualityStatus({'fps': '{"1":25}'});
    expect(model.data.fps, isNull);
    expect(model.data.delayText, '43 ms');
    model.setConnectionDiagnostics({'round': '1', 'transport': 'UDP'});
    expect(model.data.delayText, '43 ms');
    model.setConnectionDiagnostics({'round': '2', 'transport': 'TCP'});
    expect(model.data.delayText, '-');
    model.dispose();
  });

  test('decoder path follows the active display through idle and fallback', () {
    final ffi = _FakeFFI();
    final model = QualityMonitorModel(WeakReference(ffi));
    model.setConnectionDiagnostics({'round': '1', 'transport': 'UDP'});
    const sample = '"queue_us":4,"decode_us":7,"submit_us":1';
    model.updateQualityStatus({
      'codec_format': 'H265',
      'frame_times': '{"0":{$sample,"decoder_path":"D3D11VA → GPU"},'
          '"1":{$sample,"decoder_path":"D3D11VA → RAM"}}',
    });
    expect(model.data.codecFormat, 'H265');
    expect(model.codecLabel, 'H265 · D3D11VA → GPU');
    model.updateQualityStatus({'frame_times': '{}'});
    expect(model.codecLabel, 'H265 · D3D11VA → GPU');
    ffi.ffiModel.pi.currentDisplay = 1;
    expect(model.codecLabel, 'H265 · D3D11VA → RAM');
    model.updateQualityStatus({
      'frame_times': '{"1":{$sample,"decoder_path":"CPU"}}',
    });
    expect(model.codecLabel, 'H265 · CPU');
    model.updateQualityStatus({'frame_times': '{"1":{$sample}}'});
    expect(model.codecLabel, 'H265');
    ffi.ffiModel.pi.currentDisplay = 0;
    model.updateQualityStatus({
      'codec_format': 'AV1',
      'frame_times': '{"0":{$sample,"decoder_path":"D3D11VA → GPU"}}',
    });
    expect(model.codecLabel, 'AV1');
    model.updateQualityStatus({'codec_format': 'H264'});
    expect(model.codecLabel, 'H264');
    model.setConnectionDiagnostics({'round': '2', 'transport': 'TCP'});
    expect(model.codecLabel, '-');
    model.dispose();
  });

  test('timings follow their display and reset at idle and reconnect', () {
    final ffi = _FakeFFI();
    final model = QualityMonitorModel(WeakReference(ffi));
    model.setConnectionDiagnostics({'round': '4', 'transport': 'TCP'});
    model.updateQualityStatus({
      'fps': '{"0":57}',
      'auto_fps': '60',
      'auto_limit': 'Display',
      'frame_times': '{"0":{"queue_us":44,"decode_us":1000,"submit_us":680},'
          '"1":{"queue_us":22,"decode_us":1600,"submit_us":540}}',
    });
    expect(model.frameTimes?.decode, 1000);
    expect(model.autoFps, 60);
    expect(model.autoLimit, 'Display');
    model.updateQualityStatus({'delay': '16', 'frame_times': '', 'fps': ''});
    expect(model.data.fps, '57');
    ffi.ffiModel.pi.currentDisplay = 1;
    expect(model.frameTimes?.queue, 22);
    model.updateQualityStatus({'frame_times': '{}'});
    expect(model.frameTimes, isNull);
    expect(model.hasFrameTimes, isTrue);
    expect(model.autoFps, isNull);
    expect(model.autoLimit, isNull);
    model.setConnectionDiagnostics({'round': '5', 'transport': 'UDP'});
    expect(model.hasFrameTimes, isFalse);
    model.dispose();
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
