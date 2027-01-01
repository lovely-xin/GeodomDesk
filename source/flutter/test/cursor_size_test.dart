import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/remote_page.dart';
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/native/custom_cursor.dart';
import 'package:flutter_hbb/utils/image.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';
import 'package:image/image.dart' as img;
import 'package:provider/provider.dart';
import 'package:uuid/uuid.dart';

class _Canvas extends ChangeNotifier implements CanvasModel {
  _Canvas(String style)
      : viewStyle = ViewStyle(
            style: style,
            width: 200,
            height: 160,
            displayWidth: 400,
            displayHeight: 320);
  @override
  final ViewStyle viewStyle;
  @override
  final devicePixelRatio = 1.0;
  @override
  double scale = 0.25;
  @override
  final imageOverflow = false.obs;
  @override
  bool get cursorEmbedded => false;
  @override
  Size get size => const Size(200, 160);
  @override
  double get x => 0;
  @override
  double get y => 0;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Input extends Fake implements InputModel {
  @override
  final relativeMouseMode = false.obs;
}

class _Display extends Display {
  @override
  double scale = 1.0;
}

class _Peer extends Fake implements FfiModel {
  @override
  final pi = PeerInfo();
  @override
  Rect get rect => const Rect.fromLTWH(-400, -320, 400, 320);
  @override
  bool get isPeerLinux => pi.platform == kPeerPlatformLinux;
  @override
  bool get isPeerWindows => pi.platform == kPeerPlatformWindows;
}

class _FFI extends Fake implements FFI {
  _FFI(this.canvasModel);
  @override
  var sessionId = const Uuid().v4obj();
  @override
  final CanvasModel canvasModel;
  @override
  final ffiModel = _Peer();
  @override
  final inputModel = _Input();
  @override
  var id = '';
}

class _Cursor extends CursorModel {
  _Cursor(this.cache, FFI ffi) : super(WeakReference(ffi));
  @override
  final CursorData cache;
}

class _Scroll extends ScrollController {
  void changed() => notifyListeners();
  bool get listening => hasListeners;
}

class _OverlayCanvas extends _Canvas {
  _OverlayCanvas(String style, this.scrollStyle) : super(style);

  @override
  late WeakReference<FFI> parent;
  @override
  final ScrollStyle scrollStyle;
  @override
  final _Scroll scrollHorizontal = _Scroll();
  @override
  final _Scroll scrollVertical = _Scroll();
  @override
  double scrollX = .125;
  @override
  double scrollY = .0625;
  @override
  double get x => (size.width - 400 * scale) / 2;
  @override
  double get y => (size.height - 320 * scale) / 2;

  @override
  void dispose() {
    scrollHorizontal.dispose();
    scrollVertical.dispose();
    super.dispose();
  }
}

class _ScrolledImageCanvas extends _OverlayCanvas {
  _ScrolledImageCanvas() : super(kRemoteViewStyleCustom, ScrollStyle.scrollbar) {
    scale = 1;
    scrollX = scrollY = 0;
    imageOverflow.value = true;
  }

  @override
  int getDisplayWidth() => 400;
  @override
  int getDisplayHeight() => 320;
  @override
  void updateScrollPercent() {
    scrollX = scrollHorizontal.offset / getDisplayWidth();
    scrollY = scrollVertical.offset / getDisplayHeight();
  }
}

class _OverlayCursor extends CursorModel {
  _OverlayCursor(FFI ffi, this.image) : super(WeakReference(ffi));

  @override
  final ui.Image image;
  @override
  double get hotx => 8;
  @override
  double get hoty => 12;
  @override
  double get x => 160;
  @override
  double get y => 120;
}

void main() {
  final binding = TestWidgetsFlutterBinding.ensureInitialized();
  final channel = Platform.isWindows
      ? SystemChannels.mouseCursor
      : const MethodChannel('flutter_custom_cursor');
  final registrations = <Map<dynamic, dynamic>>[];
  setUp(() {
    registrations.clear();
    binding.defaultBinaryMessenger.setMockMethodCallHandler(channel,
        (call) async {
      if (!call.method.startsWith('createCustomCursor')) return null;
      final args = call.arguments as Map<dynamic, dynamic>;
      registrations.add(args);
      return args['name'];
    });
  });
  tearDown(() =>
      binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, null));
  for (final direction in [TextDirection.ltr, TextDirection.rtl]) {
    testWidgets('desktop horizontal scroll uses the peer origin in $direction',
        (tester) async {
      final canvas = _ScrolledImageCanvas();
      final ffi = _FFI(canvas);
      canvas.parent = WeakReference<FFI>(ffi);
      addTearDown(canvas.dispose);
      const image = ValueKey('peer-image');
      await tester.pumpWidget(Directionality(
        textDirection: direction,
        child: MediaQuery(
          data: const MediaQueryData(devicePixelRatio: 1.5),
          child: Align(
            alignment: Alignment.topLeft,
            child: MultiProvider(
              providers: [
                ChangeNotifierProvider<ImageModel>(
                    create: (_) => ImageModel(WeakReference<FFI>(ffi))),
                ChangeNotifierProvider<CanvasModel>.value(value: canvas),
              ],
              child: ImagePaint(
                ffi: ffi,
                id: 'horizontal',
                zoomCursor: false.obs,
                cursorOverImage: false.obs,
                keyboardEnabled: true.obs,
                remoteCursorMoved: false.obs,
                listenerBuilder: (child) => KeyedSubtree(key: image, child: child),
              ),
            ),
          ),
        ),
      ));
      final painted = <Offset>[];
      final mapped = <Offset>[];
      for (final x in [0.0, 32.0, 200.0]) {
        canvas.scrollHorizontal.jumpTo(x);
        await tester.pump();
        painted.add(tester.getTopLeft(find.byKey(image)));
        mapped.add(
            CanvasCoords.fromCanvasModel(canvas).imageOrigin(ffi.ffiModel.rect!));
      }
      await tester.pumpWidget(const SizedBox.shrink());
      expect(mapped, const [Offset.zero, Offset(-32, 0), Offset(-200, 0)]);
      expect(painted, mapped);
    });
  }

  for (final (style, scroll, zoom) in [
    (kRemoteViewStyleAdaptive, ScrollStyle.scrollauto, false),
    (kRemoteViewStyleAdaptive, ScrollStyle.scrollauto, true),
    (kRemoteViewStyleCustom, ScrollStyle.scrollbar, false),
    (kRemoteViewStyleOriginal, ScrollStyle.scrolledge, true),
    (kRemoteViewStyleOriginal, ScrollStyle.scrollbar, false),
  ]) {
    testWidgets('remote cursor hotspot $style $scroll zoom=$zoom', (tester) async {
      final overflow = scroll != ScrollStyle.scrollauto;
      final canvas = _OverlayCanvas(style, scroll)..scale = overflow ? 1 : .5;
      canvas.imageOverflow.value = overflow;
      final ffi = _FFI(canvas);
      canvas.parent = WeakReference<FFI>(ffi);
      final recorder = ui.PictureRecorder();
      ui.Canvas(recorder).drawCircle(const Offset(8, 12), 2, ui.Paint());
      final picture = recorder.endRecording();
      final image = picture.toImageSync(24, 24);
      picture.dispose();
      final cursor = _OverlayCursor(ffi, image);
      addTearDown(canvas.dispose);
      addTearDown(image.dispose);
      addTearDown(cursor.dispose);

      final zoomState = zoom.obs;
      Widget view(_OverlayCanvas current) => MediaQuery(
            data: const MediaQueryData(devicePixelRatio: 1.5),
            child: MultiProvider(
              providers: [
                ChangeNotifierProvider<CanvasModel>.value(value: current),
                ChangeNotifierProvider<CursorModel>.value(value: cursor),
              ],
              child: CursorPaint(id: 'overlay', zoomCursor: zoomState),
            ),
          );
      await tester.pumpWidget(view(canvas));

      Offset hotspot() {
        final painter = tester.widget<CustomPaint>(find.byType(CustomPaint))
            .painter as ImagePainter;
        final scaled = zoomState.value || style == kRemoteViewStyleOriginal;
        expect(painter.scale, scaled ? canvas.scale : 1.0);
        return Offset(painter.x + 8, painter.y + 12) * painter.scale;
      }

      if (overflow) {
        // The 400 x 320 image is scrolled by (50, 20), then (100, 20).
        expect(hotspot(), const Offset(110, 100));
        canvas.scrollX = .25;
        canvas.scrollHorizontal.changed();
        await tester.pump();
        expect(hotspot(), const Offset(60, 100));
        canvas.scrollY = .125;
        canvas.scrollVertical.changed();
        await tester.pump();
        expect(hotspot(), const Offset(60, 80));

        final next = _OverlayCanvas(style, scroll)
          ..parent = WeakReference<FFI>(ffi)
          ..scale = 1;
        next.imageOverflow.value = true;
        addTearDown(next.dispose);
        await tester.pumpWidget(view(next));
        expect(hotspot(), const Offset(110, 100));
        expect(canvas.scrollHorizontal.listening, isFalse);
        expect(canvas.scrollVertical.listening, isFalse);
        expect(next.scrollHorizontal.listening, isTrue);
        expect(next.scrollVertical.listening, isTrue);
        await tester.pumpWidget(const SizedBox.shrink());
        expect(next.scrollHorizontal.listening, isFalse);
        expect(next.scrollVertical.listening, isFalse);
      } else {
        expect(hotspot(), const Offset(80, 60));
        zoomState.value = !zoom;
        await tester.pump();
        await tester.pump();
        expect(hotspot(), const Offset(80, 60));
        expect(canvas.scrollHorizontal.listening, isFalse);
        expect(canvas.scrollVertical.listening, isFalse);
        await tester.pumpWidget(const SizedBox.shrink());
      }
    });
  }
  for (final scenario in [
    ((4, 64), 0.5, (2, 32)),
    ((8, 8), 0.5, (12, 12)),
  ]) {
    test('native cursor size $scenario',
        () => _checkSize(scenario, registrations));
  }
  test('cursor resize limits preserve the last valid raster', () async {
    for (final size in [(30, 20), (20, 30)]) {
      await _checkResizeLimits(size, registrations);
      registrations.clear();
    }
  });
  for (final pattern in [
    ([128, 0, 0, 128], 128),
    ([255, 0, 0, 255, 0, 0, 0, 0], 127),
  ]) {
    test('Windows peer cursor alpha survives resizing $pattern',
        () => _checkWindowsPeerAlpha(pattern, registrations));
  }
  for (final (style, zoom) in [
    (kRemoteViewStyleOriginal, false),
    (kRemoteViewStyleAdaptive, false),
    (kRemoteViewStyleAdaptive, true),
    (kRemoteViewStyleCustom, false),
    (kRemoteViewStyleCustom, true),
  ]) {
    testWidgets('$style zoom=$zoom follows the live DPR and peer scale',
        (tester) => _checkView(tester, (style, zoom), registrations));
  }
}

CursorData _data((int, int) size, {Offset hotspot = Offset.zero}) {
  final image = img.Image(width: size.$1, height: size.$2, numChannels: 4);
  for (final pixel in image) {
    pixel.setRgba(64, 32, 16, 255);
  }
  image.getPixel(0, 0).setRgba(255, 0, 0, 128);
  return CursorData(
      peerId: 'size',
      id: '$size',
      image: image,
      scale: 1,
      data: Platform.isWindows
          ? image.getBytes(order: img.ChannelOrder.bgra)
          : Uint8List.fromList(img.encodePng(image)),
      hotxOrigin: hotspot.dx,
      hotyOrigin: hotspot.dy,
      width: size.$1,
      height: size.$2);
}

Future<void> _dispose(CursorModel cursor) async {
  for (final key in cursor.cachedKeys) {
    await deleteCustomCursor(key);
  }
  cursor.dispose();
}

Future<void> _checkWindowsPeerAlpha(
    (List<int>, int) pattern, List<Map<dynamic, dynamic>> registrations) async {
  const sourceSize = 64;
  const dpr = 2.0;
  const channels = 4;
  final ffi = _FFI(_Canvas(kRemoteViewStyleAdaptive));
  ffi.ffiModel.pi.platform = kPeerPlatformWindows;
  final cursor = CursorModel(WeakReference<FFI>(ffi))..id = 'alpha';
  addTearDown(() => _dispose(cursor));
  addTearDown(cursor.disposeImages);
  addTearDown(ffi.canvasModel.dispose);
  await cursor.updateCursorData(
      'alpha',
      0,
      0,
      sourceSize,
      sourceSize,
      Uint8List.fromList(List.generate(sourceSize * sourceSize * channels,
          (i) => pattern.$1[i % pattern.$1.length])));
  buildCursorOfCache(cursor, 1.0 / dpr, cursor.cache);
  await Future<void>.delayed(Duration.zero);
  final args = registrations.single;
  final targetSize = (sourceSize / dpr).ceil();
  _expectSize(args, (targetSize, targetSize));
  final bytes = args['buffer'] as Uint8List;
  if (Platform.isWindows) {
    expect(bytes.sublist(0, channels), [0, 0, pattern.$2, pattern.$2]);
  } else {
    final pixel = img.decodePng(bytes)!.getPixel(0, 0);
    expect([pixel.r, pixel.g, pixel.b, pixel.a], [255, 0, 0, pattern.$2]);
  }
}

Future<void> _checkSize(((int, int), double, (int, int)) scenario,
    List<Map<dynamic, dynamic>> registrations) async {
  final ffi = _FFI(_Canvas(kRemoteViewStyleAdaptive));
  final cursor = _Cursor(_data(scenario.$1), ffi);
  addTearDown(() => _dispose(cursor));
  addTearDown(ffi.canvasModel.dispose);
  buildCursorOfCache(cursor, scenario.$2, cursor.cache);
  await Future<void>.delayed(Duration.zero);
  final (width, height) = scenario.$3;
  expect(
      (cursor.cache.rasterWidth, cursor.cache.rasterHeight), (width, height));
  final args = registrations.single;
  final padded = Platform.isLinux && width != height;
  final side = width > height ? width : height;
  _expectSize(args, (padded ? side : width, padded ? side : height));
  if (padded) {
    final bitmap = img.decodePng(args['buffer'] as Uint8List)!;
    final artwork =
        img.copyCrop(bitmap, x: 0, y: 0, width: width, height: height);
    expect(artwork.getBytes(), img.decodePng(cursor.cache.data!)!.getBytes());
    expect(bitmap.where((p) => p.x >= width || p.y >= height).map((p) => p.a),
        everyElement(0));
  }
}

void _expectSize(Map<dynamic, dynamic> args, (int, int) expected) {
  expect((args['width'], args['height']), expected);
  final bytes = args['buffer'] as Uint8List;
  if (Platform.isWindows) {
    const channels = 4;
    expect(bytes.length, expected.$1 * expected.$2 * channels);
  } else {
    final bitmap = img.decodePng(bytes)!;
    expect((bitmap.width, bitmap.height), expected);
  }
}

Future<void> _checkResizeLimits(
    (int, int) size, List<Map<dynamic, dynamic>> registrations) async {
  const maxSide = 512;
  const sourceLongEdge = 30;
  const validScale = maxSide / sourceLongEdge;
  final ffi = _FFI(_Canvas(kRemoteViewStyleAdaptive));
  const hotspot = Offset(4, 7);
  final cursor = _Cursor(_data(size, hotspot: hotspot), ffi);
  addTearDown(() => _dispose(cursor));
  addTearDown(ffi.canvasModel.dispose);
  buildCursorOfCache(cursor, validScale, cursor.cache);
  await Future<void>.delayed(Duration.zero);
  final raster = ((size.$1 * validScale).ceil(), (size.$2 * validScale).ceil());
  final expectedHotspot =
      (hotspot.dx * raster.$1 / size.$1, hotspot.dy * raster.$2 / size.$2);
  _expectSize(
      registrations.single, Platform.isLinux ? (maxSide, maxSide) : raster);
  expect((registrations.single['hotX'], registrations.single['hotY']),
      expectedHotspot);
  // Fail on a small allocation before reaching unsafe sizes without the guard.
  for (final scale in [
    (maxSide + 1) / sourceLongEdge,
    double.maxFinite,
    double.infinity,
    double.nan,
    0.0,
    -1.0,
  ]) {
    buildCursorOfCache(cursor, scale, cursor.cache);
    await Future<void>.delayed(Duration.zero);
    expect(cursor.cache.scale, validScale);
    expect((cursor.cache.rasterWidth, cursor.cache.rasterHeight), raster);
    expect((cursor.cache.hotx, cursor.cache.hoty), expectedHotspot);
  }
  buildCursorOfCache(cursor, 1.0, cursor.cache);
  await Future<void>.delayed(Duration.zero);
  expect(cursor.cache.scale, 1.0);
  _expectSize(registrations.last,
      Platform.isLinux ? (sourceLongEdge, sourceLongEdge) : size);
}

const _viewCases = [
  (1.0, kPeerPlatformMacOS, 2.0),
  (1.25, kPeerPlatformLinux, 2.0),
  (2.0, kPeerPlatformMacOS, 1.0),
];

Future<void> _checkView(WidgetTester tester, (String, bool) mode,
    List<Map<dynamic, dynamic>> registrations) async {
  const sourceSize = 64, customScale = 4.0;
  final canvas = _Canvas(mode.$1);
  final ffi = _FFI(canvas);
  final display = _Display();
  ffi.ffiModel.pi.displays.addAll([Display(), display]);
  ffi.ffiModel.pi.currentDisplay = 1;
  final cursor = _Cursor(_data((sourceSize, sourceSize)), ffi);
  addTearDown(() => _dispose(cursor));
  addTearDown(canvas.dispose);
  addTearDown(tester.view.resetDevicePixelRatio);
  for (final (dpr, peer, peerScale) in _viewCases) {
    ffi.ffiModel.pi.platform = peer;
    display.scale = peerScale;
    canvas.scale = mode.$1 == kRemoteViewStyleCustom
        ? customScale / dpr
        : mode.$1 == kRemoteViewStyleOriginal
            ? 1.0 / dpr
            : canvas.viewStyle.scale;
    tester.view.devicePixelRatio = dpr;
    await tester.pumpWidget(MediaQuery(
      data: MediaQueryData(devicePixelRatio: dpr),
      child: MultiProvider(
        providers: [
          ChangeNotifierProvider<ImageModel>(
              create: (_) => ImageModel(WeakReference<FFI>(ffi))),
          ChangeNotifierProvider<CanvasModel>.value(value: canvas),
          ChangeNotifierProvider<CursorModel>.value(value: cursor),
        ],
        child: ImagePaint(
          ffi: ffi,
          id: 'size',
          zoomCursor: mode.$2.obs,
          cursorOverImage: true.obs,
          keyboardEnabled: true.obs,
          remoteCursorMoved: false.obs,
        ),
      ),
    ));
    final video = tester.widget<CustomPaint>(find.byType(CustomPaint)).painter
        as ImagePainter;
    expect(video.frames, isA<ImageModel>());
    final scale = video.scale * (mode.$2 ? 1.0 : 1.0 / (canvas.scale * dpr));
    final size = sourceSize * (peer == kPeerPlatformMacOS ? peerScale : 1.0);
    final w = peer == kPeerPlatformMacOS &&
            !mode.$2 &&
            mode.$1 != kRemoteViewStyleOriginal
        ? (sourceSize * (Platform.isWindows ? dpr : 1.0)).ceil()
        : (size * scale * (Platform.isWindows ? dpr : 1.0)).ceil();
    final key = cursor.nativeKey(cursor.cache, cursor.cache.scale);
    _expectSize(registrations.singleWhere((v) => v['name'] == key), (w, w));
  }
  await tester.pumpWidget(const SizedBox.shrink());
}
