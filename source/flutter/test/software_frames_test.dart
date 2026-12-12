import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/desktop_render_texture.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

class _Canvas extends Fake implements CanvasModel {
  @override
  Future<void> updateViewStyle({
    bool refreshMousePos = true,
    bool notify = true,
    bool userInitiated = false,
  }) async {}
  @override
  Future<void> updateScrollStyle() async {}
  @override
  Future<void> initializeEdgeScrollEdgeThickness() async {}
}

class _Cursor extends Fake implements CursorModel {
  @override
  updateDisplayOrigin(double x, double y, {updateCursorPos = true}) {}
}

class _Peer extends Fake implements FfiModel {
  @override
  final pi = PeerInfo()
    ..isSupportMultiUiSession = true
    ..currentDisplay = kAllDisplayValue
    ..displays.addAll(List.generate(2, (i) => Display()
      ..x = i.toDouble()
      ..width = 1
      ..height = 1));
  @override
  Rect? get rect => const Rect.fromLTWH(0, 0, 2, 1);
}

class _View extends Fake implements FFI {
  @override
  final ffiModel = _Peer();
  @override
  final canvasModel = _Canvas();
  @override
  final cursorModel = _Cursor();
  @override
  var sessionId = const Uuid().v4obj();
  @override
  var id = 'video';
  @override
  var closed = false;
  @override
  int sessionEpoch = 0;
  @override
  late final imageModel = ImageModel(WeakReference<FFI>(this));
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final red = Uint8List.fromList([255, 0, 0, 255]);
  final blue = Uint8List.fromList([0, 0, 255, 255]);

  testWidgets('explicit original zoom wins over pinch and keyboard restore',
      (tester) async {
    final view = _View();
    final canvas = CanvasModel(WeakReference<FFI>(view));
    addTearDown(canvas.dispose);
    canvas.setDesktopViewport(const Size(800, 600), 2);
    void original({bool user = false}) => canvas.applyViewStyle(
        kRemoteViewStyleOriginal, refreshMousePos: false, userInitiated: user);
    original();
    expect(canvas.scale, 0.5);
    canvas.update(10, 20, 1.3);
    original();
    expect(canvas.scale, 1.3);
    canvas.saveMobileOffsetBeforeSoftKeyboard();
    canvas.restoreMobileOffsetAfterSoftKeyboard();
    original(user: true);
    expect(canvas.scale, 0.5);
    await tester.pump(const Duration(milliseconds: 150));
    expect(canvas.scale, 0.5);
    canvas.update(4, 5, 0.8);
    canvas.saveMobileOffsetBeforeSoftKeyboard();
    canvas.update(6, 7, 1.1);
    canvas.restoreMobileOffsetAfterSoftKeyboard();
    await tester.pump(const Duration(milliseconds: 150));
    expect(canvas.scale, 0.8);
    expect(Offset(canvas.x, canvas.y), const Offset(4, 5));
  });

  test('RGBA keeps a good image and drops invalid or late frames', () async {
    final view = _View();
    final image = view.imageModel;
    final pi = view.ffiModel.pi..currentDisplay = 0;
    addTearDown(image.disposeImage);
    expect(await image.decodeAndUpdate(0, red), isTrue);
    final good = image.image;
    expect(await image.decodeAndUpdate(0, Uint8List(3)), isFalse);
    expect(image.image, same(good));
    final pending = image.decodeAndUpdate(0, blue);
    pi.currentDisplay = 1;
    expect(await pending, isFalse);
    expect(image.image, same(good));
    expect(await image.decodeAndUpdate(0, red), isFalse);
    pi.isSupportMultiUiSession = false;
    expect(await image.decodeAndUpdate(0, blue), isTrue);
    final reconnect = image.decodeAndUpdate(0, red);
    view.sessionEpoch++;
    expect(await reconnect, isFalse);
    expect(await image.decodeAndUpdate(0, red), isTrue);
    final late = image.decodeAndUpdate(0, red);
    image.disposeImage();
    expect(await late, isFalse);
    expect(image.image, isNull);
    view.closed = true;
    expect(await image.decodeAndUpdate(0, blue), isFalse);
  });

  test('CPU remote and camera frames stay on their own monitors', () async {
    final view = _View();
    final image = view.imageModel;
    final texture = TextureModel(WeakReference<FFI>(view));
    addTearDown(image.disposeImage);
    expect(await image.onSoftwareFrame(0, 1, 1, red), isTrue);
    expect(await image.onSoftwareFrame(1, 1, 1, blue), isTrue);
    for (final index in [0, 1]) {
      final widget = texture.displayFrame(index, FilterQuality.none) as RawImage;
      final bytes = await widget.image!.toByteData(format: ui.ImageByteFormat.rawRgba);
      expect(bytes!.buffer.asUint8List(), index == 0 ? red : blue);
      expect(widget.filterQuality, FilterQuality.none);
    }
    view.ffiModel.pi.currentDisplay = 1;
    image.softwareFrames.retain(1, 2);
    expect(image.softwareFrames[0], isNull);
    expect(image.image, same(image.softwareFrames[1]));
    expect(await image.onSoftwareFrame(0, 1, 1, red), isFalse);
    expect(await image.onSoftwareFrame(1, 1, 1, Uint8List(3)), isFalse);
    expect(image.image, isNotNull);
  });

  test('late frames cannot repopulate closed or resized views', () async {
    final view = _View();
    final image = view.imageModel;
    addTearDown(image.disposeImage);
    final pending = image.onSoftwareFrame(0, 1, 1, red);
    image.disposeImage();
    expect(await pending, isFalse);
    final resize = image.onSoftwareFrame(0, 1, 1, red);
    view.ffiModel.pi.displays[0].width = 2;
    expect(await resize, isFalse);
    expect(await image.onSoftwareFrame(0, 1, 2, Uint8List(8)), isFalse);
    view.closed = true;
    expect(await image.onSoftwareFrame(1, 1, 1, blue), isFalse);
    expect(image.softwareFrames.isEmpty, isTrue);
  });

  test('legacy single-display frames follow the selected monitor', () async {
    final view = _View();
    view.ffiModel.pi
      ..currentDisplay = 1
      ..isSupportMultiUiSession = false;
    final image = view.imageModel;
    addTearDown(image.disposeImage);
    expect(await image.onSoftwareFrame(0, 1, 1, blue), isTrue);
    expect(image.softwareFrames[0], isNull);
    expect(image.image, same(image.softwareFrames[1]));
  });
}
