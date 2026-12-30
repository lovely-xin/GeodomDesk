import 'dart:async';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/desktop_render_texture.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/utils/image.dart' show ImagePainter;
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart' show ChangeNotifierProvider;
import 'package:uuid/uuid.dart';

import 'fixtures/client_binding.dart';

class _TextureBinding extends ClientBinding {
  @override
  bool mainSupportsExternalTextures({dynamic hint}) => true;
}

class _Canvas extends Fake implements CanvasModel {
  @override
  Future<void> updateViewStyle({
    bool refreshMousePos = true,
    bool notify = true,
    bool userInitiated = false,
    int? savedPercent,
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

class _WindowTextures extends TextureModel {
  _WindowTextures(FFI view, this.id, this.outputs)
      : super(WeakReference<FFI>(view));

  final int id;
  final Map<int, int> outputs;
  final created = <int>[];
  final released = <int>[];
  Completer<int>? pendingHandle;

  @override
  List<DisplayTexture> createTextures(FFI ffi, int display) {
    created.add(display);
    return [
      DisplayTexture(
        create: () async => id + display,
        handle: (id) => pendingHandle?.future ?? Future.value(id),
        register: (ptr) => outputs[display] = ptr,
        publish: (_) {},
        release: (id) async { released.add(id); },
      ),
    ];
  }
}

class _RecoveringTextures extends _WindowTextures {
  _RecoveringTextures(FFI view, this.failCreate) : super(view, 20, {});

  final bool failCreate;
  int attempts = 0;
  final recovered = Completer<int>();
  final registrations = <int>[];

  @override
  List<DisplayTexture> createTextures(FFI ffi, int display) => [
        // Both displays have a healthy renderer. Only display 0 has a failure.
        ...super.createTextures(ffi, display),
        if (display == 0)
          DisplayTexture(
            create: () async {
              attempts++;
              return failCreate && attempts <= 2 ? null : attempts;
            },
            handle: (id) => id <= 2 ? Future.value(0) : recovered.future,
            register: registrations.add,
            publish: (id) => getTextureId(display).value = id,
            release: (id) async {
              released.add(id);
            },
          ),
      ];
}

class _VideoPainter extends ImagePainter {
  final List<ui.Image?> painted;
  _VideoPainter(ImageModel model, this.painted)
      : super(frames: model, x: 0, y: 0, scale: 1);

  @override
  void paint(Canvas canvas, Size size) {
    super.paint(canvas, size);
    painted.add(frames!.value);
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(() => platformFFI.setBindingForTesting(_TextureBinding()));

  for (final failCreate in [true, false]) {
    testWidgets('same display can recover after two failed '
        '${failCreate ? 'allocations' : 'handles'}', (tester) async {
      final view = _View();
      final model = _RecoveringTextures(view, failCreate);
      void refresh() => model.updateCurrentDisplay(kAllDisplayValue);
      refresh();
      await tester.pump();
      await tester.pump(const Duration(seconds: 2));
      expect(model.attempts, 2);
      expect(model.getTextureId(0).value, -1);
      expect(model.released, failCreate ? isEmpty : equals([1, 2]));
      expect(model.outputs, {0: 20, 1: 21});
      for (var i = 0; i < 20; i++) {
        refresh();
      }
      await tester.pump(const Duration(seconds: 1));
      expect(model.attempts, 3);
      refresh();
      await tester.pump(const Duration(seconds: 1));
      expect(model.attempts, 3);
      model.recovered.complete(71);
      await tester.pump();
      refresh();
      await tester.pump(const Duration(seconds: 1));
      expect(model.getTextureId(0).value, 3);
      expect(model.created, [0, 1]);
      expect(model.attempts, 3);
      expect(model.registrations, [71]);
      expect(model.outputs, {0: 20, 1: 21});
      final closing = model.onRemotePageDispose(true);
      await tester.pump(const Duration(milliseconds: 100));
      await closing;
      expect(model.registrations, [71, 0]);
      expect(model.released,
          unorderedEquals([if (!failCreate) ...[1, 2], 3, 20, 21]));
    });
  }

  for (final pending in [false, true]) {
    testWidgets('teardown stops same-display recovery (in flight=$pending)',
        (tester) async {
      final view = _View();
      final model = _RecoveringTextures(view, false);
      model.updateCurrentDisplay(0);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));
      model.updateCurrentDisplay(0);
      if (pending) await tester.pump(const Duration(seconds: 1));
      final closing = model.onRemotePageDispose(true);
      model.recovered.complete(42);
      await tester.pump(const Duration(seconds: 1));
      await closing;
      expect(model.attempts, pending ? 3 : 2);
      expect(model.registrations, isEmpty);
      expect(model.released, unorderedEquals([1, 2, if (pending) 3, 20]));
    });
  }

  testWidgets('repeated refreshes request only one further failed allocation',
      (tester) async {
    final view = _View();
    final model = _RecoveringTextures(view, false);
    model.recovered.complete(0);
    model.updateCurrentDisplay(0);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
    for (var i = 0; i < 20; i++) {
      model.updateCurrentDisplay(0);
      await tester.pump(const Duration(milliseconds: 10));
    }
    await tester.pump(const Duration(seconds: 2));
    await tester.pump(const Duration(seconds: 2));
    expect(model.attempts, 3);
    expect(model.released, [1, 2, 3]);
    final closing = model.onRemotePageDispose(true);
    await tester.pump(const Duration(milliseconds: 100));
    await closing;
  });

  testWidgets('tab handoff detaches before reply and rejects late old handles',
      (tester) async {
    final view = _View();
    final outputs = <int, int>{};
    final source = _WindowTextures(view, 11, outputs);
    final next = _WindowTextures(view, 22, outputs);
    source.updateCurrentDisplay(1);
    await tester.pump();
    expect(outputs, {1: 12});
    source.pendingHandle = Completer<int>();
    source.updateCurrentDisplay(kAllDisplayValue);
    await tester.pump();

    next.beginWindowTransfer();
    next.updateCurrentDisplay(0);
    expect(next.created, isEmpty);
    source.beginWindowTransfer();
    expect(outputs, {1: 0});
    next.finishWindowTransfer(1);
    source.updateCurrentDisplay(0);
    await tester.pump();
    expect(outputs, {1: 23});
    source.pendingHandle!.complete(33);
    await source.onRemotePageDispose(false);
    await tester.pump(const Duration(milliseconds: 100));
    expect(outputs, {1: 23});
    expect(source.released, unorderedEquals([11, 12]));
    expect(next.created, [1]);
    final closing = next.onRemotePageDispose(true);
    await tester.pump(const Duration(milliseconds: 100));
    await closing;
    expect(outputs, {1: 0});
  });

  test('closing during texture setup cannot attach to the next display', () async {
    for (final waitForHandle in [false, true]) {
      final created = Completer<int>();
      final resolving = Completer<void>();
      final output = Completer<int>();
      final events = <String>[];
      final texture = DisplayTexture(
        create: () => created.future,
        handle: (id) {
          resolving.complete();
          return output.future;
        },
        register: (ptr) => events.add('register $ptr'),
        publish: (id) => events.add('publish $id'),
        release: (id) async { events.add('release $id'); },
      );
      if (waitForHandle) {
        created.complete(42);
        await resolving.future;
      }
      final closing = texture.close(true);
      if (!waitForHandle) created.complete(42);
      output.complete(23);
      await closing;
      await texture.close(true);
      expect(events, ['release 42']);
    }
  });

  testWidgets('a missing handle is released before the one retry',
      (tester) async {
    var creates = 0;
    final events = <int>[];
    final texture = DisplayTexture(
      create: () async => ++creates,
      handle: (id) async => id == 1 ? null : 77,
      register: events.add,
      publish: events.add,
      release: (id) async { events.add(-id); },
    );
    await tester.pump();
    expect(events, [-1]);
    await tester.pump(const Duration(milliseconds: 100));
    await texture.ready;
    expect(events, [-1, 77, 2]);
    final closing = texture.close(true);
    expect(events.last, 0);
    await tester.pump(const Duration(milliseconds: 100));
    await closing;
    await texture.close(true);
    expect(events, [-1, 77, 2, 0, -2]);
  });

  testWidgets('failed texture setup is bounded and close cancels a retry',
      (tester) async {
    for (final cancel in [false, true]) {
      var creates = 0;
      final released = <int>[];
      final texture = DisplayTexture(
        create: () async => ++creates,
        handle: (_) async => 0,
        register: (_) => fail('invalid registration'),
        publish: (_) => fail('invalid publication'),
        release: (id) async { released.add(id); },
      );
      await tester.pump();
      final closing = cancel ? texture.close(true) : null;
      await tester.pump(const Duration(milliseconds: 100));
      await texture.ready;
      await closing;
      await texture.close(true);
      expect(released, cancel ? [1] : [1, 2]);
      expect(creates, released.length);
    }
  });

  test('close during failed handle cleanup never registers a stale pointer',
      () async {
    final releasing = Completer<void>();
    final released = Completer<void>();
    final events = <String>[];
    final texture = DisplayTexture(
      create: () async {
        events.add('create');
        return 17;
      },
      handle: (_) async => throw StateError('no output'),
      register: (ptr) => events.add('register $ptr'),
      publish: (id) => events.add('publish $id'),
      release: (id) async {
        events.add('release $id');
        releasing.complete();
        await released.future;
      },
    );
    await releasing.future;
    final closing = texture.close(false);
    released.complete();
    await closing;
    await texture.close(true);
    expect(events, ['create', 'release 17']);
  });

  testWidgets('display teardown detaches immediately and releases once',
      (tester) async {
    final events = <int>[];
    final texture = DisplayTexture(
      create: () async => 7,
      handle: (id) async => 77,
      register: events.add,
      publish: events.add,
      release: (id) async { events.add(-id); },
    );
    await texture.ready;
    final closing = texture.close(true);
    expect(events, [77, 7, 0]);
    await tester.pump(const Duration(milliseconds: 100));
    await closing;
    await texture.close(true);
    expect(events, [77, 7, 0, -7]);
  });

  final red = Uint8List.fromList([255, 0, 0, 255]);
  final blue = Uint8List.fromList([0, 0, 255, 255]);

  testWidgets('video redraws the latest frame without rebuilding the view',
      (tester) async {
    final view = _View();
    view.ffiModel.pi.currentDisplay = 0;
    final model = view.imageModel;
    addTearDown(model.disposeImage);
    final painted = <ui.Image?>[];
    var builds = 0;
    await tester.pumpWidget(Builder(builder: (_) {
      builds++;
      return CustomPaint(painter: _VideoPainter(model, painted));
    }));
    for (final pixels in [red, blue]) {
      expect(await tester.runAsync(() => model.decodeAndUpdate(0, pixels)), isTrue);
      await tester.pump();
      expect(painted.last, same(model.image));
    }
    expect(builds, 1);
  });

  testWidgets('software updates leave the other monitor widget intact',
      (tester) async {
    final view = _View();
    final image = view.imageModel;
    final texture = TextureModel(WeakReference<FFI>(view));
    addTearDown(image.disposeImage);
    Future<bool?> show(int index, Uint8List data) => tester.runAsync(
        () => image.onSoftwareFrame(index, 1, 1, data));

    await tester.pumpWidget(ChangeNotifierProvider.value(
      value: image,
      child: Stack(textDirection: TextDirection.ltr, children: [
        texture.watchDisplayFrame(0, FilterQuality.none),
        texture.watchDisplayFrame(1, FilterQuality.none),
      ]),
    ));
    expect(find.byType(Texture), findsNWidgets(2));
    expect(await show(0, red), isTrue);
    await tester.pump();
    expect(find.byType(Texture), findsNothing);
    expect(find.byType(RawImage), findsNWidgets(2));
    expect(tester.widget<RawImage>(find.byType(RawImage).last).image, isNull);
    expect(await show(1, blue), isTrue);
    await tester.pump();
    final other = tester.widget<RawImage>(find.byType(RawImage).last);
    expect(other.image, same(image.softwareFrames[1]));
    expect(await show(0, blue), isTrue);
    await tester.pump();
    expect(tester.widget<RawImage>(find.byType(RawImage).first).image,
        same(image.softwareFrames[0]));
    expect(tester.widget<RawImage>(find.byType(RawImage).last), same(other));
  });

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

  test('a same-size display change cancels only that monitor’s decode', () async {
    final view = _View();
    final image = view.imageModel;
    addTearDown(image.disposeImage);
    final first = image.onSoftwareFrame(0, 1, 1, red);
    final other = image.onSoftwareFrame(1, 1, 1, blue);
    image.softwareFrames.invalidatePending(0);
    expect(await first, isFalse);
    expect(await other, isTrue);
    expect(image.softwareFrames[0], isNull);
    expect(image.softwareFrames[1], isNotNull);

    final beforePrivacy = image.onSoftwareFrame(1, 1, 1, red);
    image.softwareFrames.invalidatePending();
    expect(await beforePrivacy, isFalse);
    expect(await image.onSoftwareFrame(1, 1, 1, red), isTrue);

    final old = image.onSoftwareFrame(0, 1, 1, blue);
    image.softwareFrames.retain(1, 2);
    image.softwareFrames.retain(kAllDisplayValue, 2);
    expect(await old, isFalse);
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
