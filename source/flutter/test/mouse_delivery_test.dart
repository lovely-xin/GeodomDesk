import 'dart:async';
import 'dart:convert';
import 'dart:math' show Point;
import 'dart:ui' show Offset, PointerDeviceKind, Rect, Size;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart' show MethodChannel;
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common/widgets/remote_input.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart' show DialogBuilder, OverlayDialogManager, SessionID;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/main.dart' show fixedScaleBuilder, kWindowId;
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:uuid/uuid.dart';

class _Binding extends Fake implements RustdeskImpl {
  int waitingCalls = 0;

  @override
  Future<void> sessionOnWaitingForImageDialogShow(
      {required SessionID sessionId, dynamic hint}) async {
    waitingCalls++;
  }

  int focusCalls = 0;
  @override
  void sessionEnterOrLeave(
      {required SessionID sessionId,
      required bool enter,
      required bool windowFocusLost,
      dynamic hint}) {
    focusCalls++;
  }

  @override
  void setCurSessionId({required SessionID sessionId, dynamic hint}) {
    focusCalls++;
  }

  final changes = <String>[];
  final order = <String>[];
  int scrolls = 0;

  @override
  Future<void> sessionSendPointer(
      {required SessionID sessionId, required String msg, dynamic hint}) async {
    pointerEvents.add(jsonDecode(msg)['v']['t'] as String);
  }

  final pointerEvents = <String>[];

  final moves = <(String, String)>[];
  final relative = <String>[];

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    final event = jsonDecode(msg);
    if (event['relative_mouse_mode'] != null) {
      relative.add(event['relative_mouse_mode']);
    }
    if (event['type'] == 'trackpad') scrolls++;
    if (event['type'] == 'wheel') {
      final modifier = event.containsKey('ctrl') ? 'ctrl ' : '';
      order.add('${modifier}wheel ${event['x']},${event['y']}');
    }
    if ((event['type'] ?? '') == '' &&
        event.containsKey('x') && event.containsKey('y')) {
      moves.add((event['x'] as String, event['y'] as String));
      order.add('${event['x']},${event['y']}');
    }
    if (event['type'] == 'down' || event['type'] == 'up') {
      changes.add('${event['type']} ${event['buttons']}');
      order.add(changes.last);
    }
  }

  @override
  String mainGetBuildinOption({required String key, dynamic hint}) => '';
  @override
  bool mainCurrentIsWayland({dynamic hint}) => false;
  @override
  int versionToNumber({required String v, dynamic hint}) => 1;
  @override
  String translate({required String name, required String locale, dynamic hint}) =>
      name;
}

class _WaitingDialog extends Fake implements OverlayDialogManager {
  @override
  void dismissByTag(String tag) {}

  @override
  Future<T?> show<T>(DialogBuilder builder,
          {bool clickMaskDismiss = false,
          bool backDismiss = false,
          String? tag,
          bool useAnimation = true,
          Listenable? refresh,
          bool forceGlobal = false}) async =>
      null;
}

class _Cursor extends Fake implements CursorModel {
  @override
  bool isPeerControlProtected = false;
  @override
  bool gotMouseControl = true;

  @override
  bool shouldBlock(double x, double y) => false;
  final queued = <Offset>[];
  @override
  bool queueMove(double x, double y) {
    queued.add(Offset(x, y));
    return true;
  }
  @override
  bool isInRemoteRect(Offset offset) => true;
  @override
  void clearRemoteWindowCoords() {}
  @override
  void trySetRemoteWindowCoords() {}
  @override
  Future<void> updatePan(Offset delta, Offset localPosition, bool touch) async {}

}

class _Canvas extends Fake implements CanvasModel {
  @override
  double devicePixelRatio = 1.0;
  @override
  double x = 0;
  @override
  double y = 0;
  @override
  double scale = 1;
  @override
  double get scrollX => 0;
  @override
  double get scrollY => 0;
  @override
  ScrollStyle get scrollStyle => ScrollStyle.scrollauto;
  @override
  Size size = const Size(640, 480);
  @override
  void updateLocalCursor(double x, double y) {}
  @override
  void moveDesktopMouse(double x, double y) {
    this.x = -32;
    this.y = -64;
  }
}

class _Display extends Fake implements FfiModel {
  @override
  bool isPeerMobile = true;
  @override
  bool get isPeerAndroid => isPeerMobile;
  @override
  bool get touchMode => true;
  @override
  bool get keyboard => true;
  @override
  Rect rect = const Rect.fromLTWH(0, 0, 1920, 1080);
}

class _PhysicalInput extends InputModel {
  _PhysicalInput(FFI session) : super(WeakReference(session));
  @override
  bool get isViewOnly => false;
  @override
  String peerPlatform = 'Linux';
}

class _Session extends Fake implements FFI {
  @override
  late final InputModel inputModel;
  @override
  bool closed = false;
  @override
  final _Canvas canvasModel = _Canvas();
  @override
  final _Display ffiModel = _Display();
  @override
  final String id = 'mouse-test';
  @override
  final SessionID sessionId = const Uuid().v4obj();
  @override
  final _Cursor cursorModel = _Cursor();
  @override
  ConnType connType = ConnType.defaultConn;
}

class _DragWindows extends RemoteDragWindows {
  var pending = Completer<List<RemoteWindowCoords>>();

  @override
  Future<List<RemoteWindowCoords>> readWindows() => pending.future;

  @override
  Future<Rect> readFrame() async => const Rect.fromLTWH(0, 0, 600, 600);
}

class _Input extends InputModel {
  _Input(FFI session) : super(WeakReference(session));
  @override
  bool get isViewOnly => false;
  @override
  bool get useEdgeScroll => false;
  @override
  bool keyboardPerm = true;
  @override
  String peerPlatform = 'Windows';
  @override
  String get peerVersion => kMinVersionForRelativeMouseMode;

  // The viewer can lose its entire image between a press and release.
  @override
  Point<double>? handlePointerDevicePos(
      String kind, double x, double y, bool isMove, String evtType,
      {bool onExit = false,
      int buttons = kPrimaryMouseButton,
      bool moveCanvas = true,
      bool edgeScroll = false}) =>
      x < 0 ? null : Point<double>(x, y);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Session session;
  late _Binding binding;
  late _Input input;

  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    session = _Session();
    input = _Input(session);
    session.inputModel = input;
  });
  tearDown(() => input.disposeRelativeMouseMode());

  const mouse = PointerDeviceKind.mouse;
  void press(int button) => input.onPointDownImage(
      PointerDownEvent(
          kind: mouse, buttons: button, position: const Offset(8, 8)));
  const outside = PointerUpEvent(kind: mouse, position: Offset(-30, 8));

  testWidgets('relative mouse setup respects cancellation and later requests',
      (tester) async {
    final previousId = kWindowId;
    kWindowId = 42;
    addTearDown(() => kWindowId = previousId);
    final messenger = tester.binding.defaultBinaryMessenger;
    final nativeCalls = <String>[];
    final setup = <Completer<void>>[];
    Future<void> waitForSetup() {
      final request = Completer<void>();
      setup.add(request);
      return request.future;
    }
    messenger.setMockMethodCallHandler(
        const MethodChannel('mixin.one/flutter_multi_window'), (call) async {
      expect(call.method, 'getFrame');
      await waitForSetup();
      return {'x': 0.0, 'y': 0.0, 'width': 640.0, 'height': 480.0};
    });
    messenger.setMockMethodCallHandler(
        const MethodChannel('org.rustdesk.rustdesk/host'), (call) async {
      nativeCalls.add(call.method);
      if (call.method == 'enableNativeRelativeMouseMode') await waitForSetup();
      return true;
    });
    input.updateImageWidgetSize(const Size(640, 480));
    for (final cancel in <void Function()>[
      () => input.setRelativeMouseMode(false),
      () => input.onMousePermissionChanged(false),
    ]) {
      expect(input.setRelativeMouseMode(true), isTrue);
      expect(input.relativeMouseMode.value, isFalse);
      cancel();
      setup.last.complete();
      await tester.pump();
      expect(input.relativeMouseMode.value, isFalse);
      expect(binding.relative, isNot(contains('1')));
      if (nativeCalls.isNotEmpty) {
        expect(nativeCalls.last, 'disableNativeRelativeMouseMode');
      }
    }
    expect(input.setRelativeMouseMode(true), isTrue);
    final stale = setup.last;
    input.setRelativeMouseMode(false);
    expect(input.setRelativeMouseMode(true), isTrue);
    setup.last.complete();
    await tester.pump();
    expect(input.relativeMouseMode.value, isTrue);
    stale.complete();
    await tester.pump();
    final transfer = _Session()..connType = ConnType.fileTransfer;
    final idle = _Input(transfer);
    transfer.inputModel = idle;
    idle.setRelativeMouseMode(false);
    idle.disposeRelativeMouseMode();
    expect(input.relativeMouseMode.value, isTrue);
    expect(binding.relative, ['1']);
    input.onMousePermissionChanged(false);
    expect(input.relativeMouseMode.value, isFalse);

    expect(input.setRelativeMouseMode(true), isTrue);
    input.disposeRelativeMouseMode();
    setup.last.complete();
    await tester.pump();
    expect(input.relativeMouseMode.value, isFalse);
    expect(binding.relative, ['1', '0']);
  });

  testWidgets('slow first frames never activate the peer or send input',
      (tester) async {
    final model = FfiModel(WeakReference<FFI>(session));
    final dialogs = _WaitingDialog();
    for (final type in [ConnType.defaultConn, ConnType.viewCamera]) {
      session.connType = type;
      model.showConnectedWaitingForImage(dialogs, session.sessionId,
          'success', 'Successful', kMsgboxTextWaitingForImage);
      await tester.pump(const Duration(seconds: 5));
    }
    // An OS activation would hit the unimplemented binding on the fake.
    expect(binding.waitingCalls, 2);
    expect(binding.moves, isEmpty);
    expect(binding.changes, isEmpty);
    model.clear();
    model.dispose();
  });

  test('entering a camera view does not acquire system input', () {
    session.connType = ConnType.viewCamera;
    input.enterOrLeave(true);
    expect(binding.focusCalls, 0);
    expect(binding.changes, isEmpty);
  });

  _PhysicalInput windowsViewer() {
    final physical = _PhysicalInput(session)..peerPlatform = 'Windows';
    addTearDown(physical.disposeRelativeMouseMode);
    return physical;
  }

  void clickAt(_PhysicalInput physical, double x, double y) {
    final position = Offset(CanvasModel.leftToEdge + x, CanvasModel.topToEdge + y);
    physical.onPointDownImage(PointerDownEvent(
        kind: mouse, buttons: kPrimaryMouseButton, position: position));
    physical.onPointUpImage(PointerUpEvent(kind: mouse, position: position));
  }

  for (final dpr in [1.0, 1.25, 1.5, 2.0]) {
    test('desktop edge pixels stay on their own monitor at DPR $dpr', () {
      final physical = windowsViewer();
      session.canvasModel
        ..devicePixelRatio = dpr
        ..scale = 1 / dpr
        ..size = Size(1920 / dpr, 1080 / dpr);
      session.ffiModel.rect = const Rect.fromLTWH(-1920, -1080, 1920, 1080);
      clickAt(physical, 1919 / dpr, 1079 / dpr);
      clickAt(physical, 1918 / dpr, 1078 / dpr);
      session.ffiModel.rect = const Rect.fromLTWH(0, 0, 1920, 1080);
      clickAt(physical, 1919 / dpr, 1079 / dpr);
      expect(binding.order, [
        '-1,-1', 'down left', 'up left',
        '-2,-2', 'down left', 'up left',
        '1919,1079', 'down left', 'up left',
      ]);
    });
  }

  test('desktop edge mapping follows a resized window at a new DPR', () {
    final physical = windowsViewer();
    session.ffiModel.rect = const Rect.fromLTWH(-1280, -720, 1280, 720);
    session.canvasModel
      ..devicePixelRatio = 1.5
      ..scale = 1 / 1.5
      ..size = const Size(680, 380)
      ..x = -128
      ..y = -64;
    clickAt(physical, 638, 358);
    session.canvasModel
      ..devicePixelRatio = 2
      ..scale = .5
      ..size = const Size(640, 360)
      ..x = 0
      ..y = 0;
    clickAt(physical, 638, 358);
    expect(binding.order, [
      '-131,-87', 'down left', 'up left',
      '-4,-4', 'down left', 'up left',
    ]);
  });

  test('desktop edge follows the painted image, not the viewport crop', () {
    final physical = windowsViewer();
    session.canvasModel
      ..devicePixelRatio = 2
      ..scale = .25
      ..size = const Size(520, 330)
      ..x = 20
      ..y = 30;
    clickAt(physical, 499.5, 299.5);
    session.canvasModel
      ..size = const Size(320, 180)
      ..x = 0
      ..y = 0;
    clickAt(physical, 319.5, 179.5);
    expect(binding.moves, [('1919', '1079'), ('1278', '718')]);
  });

  test('desktop edge still allows the Windows snap boundary outside', () {
    final physical = windowsViewer();
    session.canvasModel
      ..devicePixelRatio = 2
      ..scale = .5
      ..size = const Size(960, 540);
    clickAt(physical, 960, 540);
    expect(binding.moves, [('1920', '1080')]);
  });

  test('desktop edge mapping preserves fractional points across monitors', () {
    final physical = windowsViewer();
    for (final dpr in [1.25, 1.5, 2.0]) {
      session.canvasModel
        ..devicePixelRatio = dpr
        ..scale = 1.5 / dpr;
      // At 150% zoom physical (151, 149) falls inside display pixel (100, 99).
      session.ffiModel.rect = const Rect.fromLTWH(0, 0, 1920, 1080);
      clickAt(physical, 151 / dpr, 149 / dpr);
      session.ffiModel.rect = const Rect.fromLTWH(-1920, -1080, 1920, 1080);
      clickAt(physical, 151 / dpr, 149 / dpr);
      expect(binding.moves, [('100', '99'), ('-1820', '-981')]);
      binding.moves.clear();
    }
  });

  test('desktop edge separates a fractional DPR snap from the last pixel', () {
    final physical = windowsViewer();
    const dpr = 1.25;
    session.canvasModel
      ..devicePixelRatio = dpr
      ..scale = 1 / dpr
      ..size = const Size(1366 / dpr, 768 / dpr);
    session.ffiModel.rect = const Rect.fromLTWH(0, 0, 1366, 768);
    clickAt(physical, 1365 / dpr, 767 / dpr);
    clickAt(physical, 1366 / dpr, 768 / dpr);
    clickAt(physical, 1376 / dpr, 768 / dpr);
    expect(binding.order, [
      '1365,767', 'down left', 'up left',
      '1366,768', 'down left', 'up left',
    ]);
  });

  test('desktop edge rejects invalid DPR but still releases a held press', () {
    final physical = windowsViewer();
    session.canvasModel.scale = .5;
    for (final dpr in [0.0, -1.0, double.nan, double.infinity]) {
      session.canvasModel.devicePixelRatio = dpr;
      clickAt(physical, 80, 80);
    }
    expect(binding.order, isEmpty);
    session.canvasModel.devicePixelRatio = 2;
    final position = Offset(CanvasModel.leftToEdge + 80, CanvasModel.topToEdge + 80);
    physical.onPointDownImage(PointerDownEvent(
        kind: mouse, buttons: kPrimaryMouseButton, position: position));
    session.canvasModel.devicePixelRatio = 0;
    physical.onPointUpImage(PointerUpEvent(
        kind: mouse, position: position + const Offset(5, 10)));
    expect(binding.order, ['160,160', 'down left', 'up left']);
  });

  test('the point follows the new origin, including a scroll without motion', () {
    final physical = _PhysicalInput(session);
    addTearDown(physical.disposeRelativeMouseMode);
    final pixel =
        Offset(CanvasModel.leftToEdge + 140, CanvasModel.topToEdge + 90);
    physical.onPointHoverImage(PointerHoverEvent(kind: mouse, position: pixel));
    expect(binding.moves, [('172', '154')]);
    void click() {
      physical.onPointDownImage(PointerDownEvent(
          kind: mouse, buttons: kPrimaryMouseButton, position: pixel));
      physical.onPointUpImage(PointerUpEvent(kind: mouse, position: pixel));
    }

    click();
    expect(binding.moves, hasLength(1));
    session.canvasModel.y = -80;
    click();
    expect(binding.moves, [('172', '154'), ('172', '170')]);
    expect(binding.changes, ['down left', 'up left', 'down left', 'up left']);
  });

  test('a wheel follows a stationary pointer across a pan and respects takeover', () {
    final physical = _PhysicalInput(session);
    addTearDown(physical.disposeRelativeMouseMode);
    final pixel = Offset(CanvasModel.leftToEdge + 140, CanvasModel.topToEdge + 90);
    void wheel() => physical.onPointerSignalImage(PointerScrollEvent(
        position: pixel, scrollDelta: const Offset(0, 120)));
    wheel();
    wheel();
    session.canvasModel.y = -80;
    wheel();
    session.cursorModel.isPeerControlProtected = true;
    wheel();
    expect(binding.order, [
      '140,90', 'wheel 0,-1', 'wheel 0,-1', '140,170', 'wheel 0,-1',
    ]);
  });

  test('fractional wheel motion never crosses modifiers, axes or focus', () {
    void wheel(double y, {double x = 0, int ms = 0}) =>
        input.onPointerSignalImage(PointerScrollEvent(
            timeStamp: Duration(milliseconds: ms),
            position: const Offset(8, 8),
            scrollDelta: Offset(x, y)));
    wheel(.6);
    wheel(.5);
    wheel(.5);
    input.ctrl = true;
    wheel(.6);
    wheel(0, x: -.8);
    wheel(.6);
    wheel(.6, ms: 300);
    expect(binding.order, ['8,8', 'wheel 0,-1']);
    wheel(.5, ms: 310);
    expect(binding.order.last, 'ctrl wheel 0,-1');
    wheel(-.7, ms: 320);
    input.endPointerInput();
    wheel(-.6, ms: 321);
    input.keyboardPerm = false;
    wheel(120, ms: 330);
    expect(binding.order, hasLength(3));
  });

  test('a display reset never moves a desktop pointer into a corner', () async {
    final physical = _PhysicalInput(session);
    addTearDown(physical.disposeRelativeMouseMode);
    final pixel =
        Offset(CanvasModel.leftToEdge + 140, CanvasModel.topToEdge + 90);
    void click() {
      physical.onPointDownImage(PointerDownEvent(
          kind: mouse, buttons: kPrimaryMouseButton, position: pixel));
      physical.onPointUpImage(PointerUpEvent(kind: mouse, position: pixel));
    }

    physical.refreshMousePos(); // No pointer inside the canvas yet.
    physical.onPointHoverImage(PointerHoverEvent(kind: mouse, position: pixel));
    physical.onDisplayOriginChanged(0, 0);
    expect(binding.moves, [('172', '154')]);
    click();
    await physical.moveMouse(8, 9);
    click();
    expect(binding.moves, [
      ('172', '154'),
      ('172', '154'),
      ('8', '9'),
      ('172', '154'),
    ]);
    expect(binding.changes, ['down left', 'up left', 'down left', 'up left']);

    session.ffiModel.rect = const Rect.fromLTWH(1920, 0, 1920, 1080);
    physical.onDisplayOriginChanged(1920, 0);
    expect(binding.moves, hasLength(4));
    click();
    expect(binding.moves.skip(4), [('2092', '154')]);
    expect(binding.changes.skip(4), ['down left', 'up left']);
  });

  test('a peer taking control invalidates the last absolute target', () {
    press(kPrimaryMouseButton);
    input.onPointUpImage(outside);
    session.cursorModel.isPeerControlProtected = true;
    press(kPrimaryMouseButton);
    input.onPointUpImage(outside);
    session.cursorModel.isPeerControlProtected = false;
    press(kPrimaryMouseButton);
    input.onMousePermissionChanged(false);
    input.onMousePermissionChanged(true);
    input.onPointUpImage(outside);
    press(kPrimaryMouseButton);
    input.onPointUpImage(outside);
    expect(binding.moves, [('8', '8'), ('8', '8'), ('8', '8')]);
    expect(binding.changes, [
      'down left',
      'up left',
      'down left',
      'up left',
      'down left',
      'up left',
    ]);
  });

  test('only a matching release can finish a drag beyond the image', () {
    for (final button in [
      kPrimaryMouseButton,
      kSecondaryMouseButton,
      kMiddleMouseButton,
    ]) {
      press(button);
      session.cursorModel.isPeerControlProtected = true;
      input.onPointUpImage(outside);
      input.onPointUpImage(outside);
      session.cursorModel.isPeerControlProtected = false;
    }
    expect(binding.changes, [
      'down left',
      'up left',
      'down right',
      'up right',
      'down wheel',
      'up wheel',
    ]);
  });

  test('two quick taps enqueue complete pairs before returning', () {
    input.tap(MouseButtons.left);
    input.tap(MouseButtons.left);
    expect(binding.changes, ['down left', 'up left', 'down left', 'up left']);
  });

  test('a cancelled or superseded touch releases its own press exactly once',
      () {
    final tap = input.beginTouchDrag()!;
    tap.press();
    tap.press();
    final newer = input.beginTouchDrag()!;
    newer.press();
    tap.end();
    input.onWindowBlur();
    newer.end();
    expect(binding.changes, ['down left', 'up left', 'down left', 'up left']);
    final pending = input.beginTouchDrag()!;
    final current = input.gestureEpoch;
    input.onMousePermissionChanged(false);
    expect(input.gestureEpoch, isNot(current));
    input.keyboardPerm = false;
    expect(input.beginTouchDrag(), isNull);
    input.keyboardPerm = true;
    pending.press();
    session.closed = true;
    input.tap(MouseButtons.left);
    expect(input.beginTouchDrag(), isNull);
    expect(binding.changes.length, 4);
  });

  test('chord changes release stale bits before pressing new ones', () {
    const names = ['left', 'right', 'wheel', 'back', 'forward'];
    List<String> edges(int bits, String type) => [
          for (int bit = 0; bit < names.length; bit++)
            if ((bits & (1 << bit)) != 0) '$type ${names[bit]}',
        ];
    for (var before = 1; before < 32; before++) {
      for (var after = 0; after < 32; after++) {
        binding.changes.clear();
        press(before);
        input.onPointMoveImage(PointerMoveEvent(
            kind: mouse, buttons: after, position: const Offset(9, 8)));
        input.onPointUpImage(outside);
        input.onWindowBlur();
        expect(binding.changes, [
          ...edges(before, 'down'),
          ...edges(before & ~after, 'up'),
          ...edges(after & ~before, 'down'),
          ...edges(after, 'up'),
        ], reason: '$before -> $after');
      }
    }
  });

  test('a late cancel from the old pointer cannot end a new drag', () {
    input.onPointDownImage(const PointerDownEvent(
        kind: mouse, pointer: 21, buttons: kPrimaryMouseButton));
    input.onPointDownImage(const PointerDownEvent(
        kind: mouse, pointer: 22, buttons: kMiddleMouseButton));
    input.onPointCancelImage(
        const PointerCancelEvent(kind: mouse, pointer: 21));
    input.onPointMoveImage(
        const PointerMoveEvent(kind: mouse, pointer: 21, buttons: 3));
    input.onPointUpImage(const PointerUpEvent(kind: mouse, pointer: 21));
    expect(binding.changes, ['down left', 'up left', 'down wheel']);
    input.onPointUpImage(const PointerUpEvent(kind: mouse, pointer: 22));
    expect(binding.changes.last, 'up wheel');
  });

  test('a release can carry the last drag position, but not after takeover', () {
    press(kPrimaryMouseButton);
    input.onPointUpImage(
        const PointerUpEvent(kind: mouse, position: Offset(41, 27)));
    expect(binding.order, ['8,8', 'down left', '41,27', 'up left']);
    press(kSecondaryMouseButton);
    session.cursorModel.isPeerControlProtected = true;
    input.onPointUpImage(
        const PointerUpEvent(kind: mouse, position: Offset(80, 90)));
    expect(binding.order.skip(4), ['8,8', 'down right', 'up right']);
  });

  test('no button is revived by focus, restored permission or stale motion', () {
    press(kPrimaryMouseButton | kSecondaryMouseButton);
    input.keyboardPerm = false;
    input.onMousePermissionChanged(false);
    press(kMiddleMouseButton);
    input.keyboardPerm = true;
    input.onMousePermissionChanged(true);
    input.onWindowFocus();
    input.onPointMoveImage(
        const PointerMoveEvent(kind: mouse, buttons: kMiddleMouseButton));
    input.onPointUpImage(outside);
    expect(binding.changes, ['down left', 'down right', 'up left', 'up right']);
    session.cursorModel.isPeerControlProtected = true;
    press(kMiddleMouseButton);
    session.cursorModel.isPeerControlProtected = false;
    input.onPointUpImage(
        const PointerUpEvent(kind: mouse, position: Offset(8, 8)));
    expect(binding.changes, hasLength(4));
  });

  testWidgets('a newer gesture cancels inertia and cannot inherit its delta',
      (tester) async {
    void pan() {
      input.onPointerPanZoomStart(const PointerPanZoomStartEvent());
      input.onPointerPanZoomUpdate(
          const PointerPanZoomUpdateEvent(panDelta: Offset(0, 50)));
      input.onPointerPanZoomEnd(const PointerPanZoomEndEvent());
    }

    pan();
    pan();
    await tester.pump(const Duration(milliseconds: 31));
    expect(binding.scrolls, 3);
    input.onPointerPanZoomStart(const PointerPanZoomStartEvent());
    input.onPointerPanZoomEnd(const PointerPanZoomEndEvent());
    await tester.pump(const Duration(milliseconds: 180));
    expect(binding.scrolls, 3);
    pan();
    input.onWindowBlur();
    await tester.pump(const Duration(milliseconds: 90));
    expect(binding.scrolls, 4);
    pan();
    input.keyboardPerm = false;
    input.onMousePermissionChanged(false);
    pan();
    input.keyboardPerm = true;
    input.onMousePermissionChanged(true);
    await tester.pump(const Duration(milliseconds: 90));
    expect(binding.scrolls, 5);
    pan();
    input.disposeRelativeMouseMode();
    await tester.pump(const Duration(milliseconds: 90));
    expect(binding.scrolls, 6);
  });

  for (final kind in [PointerDeviceKind.touch, PointerDeviceKind.unknown]) {
    testWidgets('Android sends one tap and one drag for a full-size $kind',
        (tester) async {
      session.ffiModel.isPeerMobile = false;
      await tester.pumpWidget(Builder(
        builder: (context) => fixedScaleBuilder(
          context,
          RawPointerMouseRegion(
            inputModel: input,
            child: RawTouchGestureDetectorRegion(
              ffi: session,
              child: const ColoredBox(color: Color(0xff123456)),
            ),
          ),
        ),
      ));

      const start = Offset(100, 100);
      Future<void> send(PointerEvent event) =>
          tester.sendEventToBinding(event.copyWith(size: 1));
      final cancelled = TestPointer(5, kind);
      await send(cancelled.down(start));
      await send(cancelled.cancel());
      await tester.pump(kDoubleTapTimeout);
      expect(binding.changes, isEmpty);

      final held = TestPointer(8, mouse);
      await tester.sendEventToBinding(held.down(start));
      expect(binding.changes, ['down left']);
      final tap = TestPointer(6, kind);
      await send(tap.down(start));
      expect(binding.changes, ['down left', 'up left']);
      binding.changes.clear();
      await tester.sendEventToBinding(held.up());
      expect(binding.changes, isEmpty);
      await send(tap.up());
      await tester.pump(kDoubleTapTimeout);
      expect(binding.changes, ['down left', 'up left']);
      expect(session.cursorModel.queued, [start]);

      final finger = TestPointer(7, kind);
      await send(finger.down(start));
      await send(finger.move(const Offset(160, 100)));
      await send(finger.move(const Offset(220, 100)));
      await tester.pump();
      expect(binding.changes.last, 'down left');
      await send(finger.up());
      expect(binding.changes.skip(2), ['down left', 'up left']);
    }, variant: TargetPlatformVariant.only(TargetPlatform.android));
  }

  testWidgets('a second contact before a mobile pinch never clicks the target',
      (tester) async {
    input.peerPlatform = kPeerPlatformAndroid;
    await tester.pumpWidget(RawTouchGestureDetectorRegion(
      ffi: session,
      child: const ColoredBox(color: Color(0xff123456)),
    ));
    for (final ms in [20, 80, 150]) {
      final one = await tester.startGesture(const Offset(100, 100));
      await tester.pump(Duration(milliseconds: ms));
      final two = await tester.startGesture(const Offset(250, 100));
      await two.moveBy(const Offset(60, 0));
      await tester.pump();
      await two.up();
      await one.up();
      await tester.pump(const Duration(milliseconds: 300));
    }
    expect(binding.changes, isEmpty);
    final tap = await tester.startGesture(const Offset(100, 100));
    await tap.up();
    expect(binding.changes, ['down left', 'up left']);
    await tester.pumpWidget(const SizedBox.shrink());
  });

  testWidgets('Android long press keeps a stationary down before dragging',
      (tester) async {
    input.peerPlatform = kPeerPlatformAndroid;
    await tester.pumpWidget(RawTouchGestureDetectorRegion(
      ffi: session,
      child: const ColoredBox(color: Color(0xff123456)),
    ));
    const start = Offset(100, 100);
    final drag = await tester.startGesture(start);
    await tester.pump(kLongPressTimeout);
    expect(binding.changes, ['down left']);
    await drag.moveTo(const Offset(140, 120));
    await drag.moveTo(const Offset(170, 120));
    expect(session.cursorModel.queued, [start, start]);
    await tester.pump(kLongPressTimeout + kPressTimeout);
    expect(session.cursorModel.queued.last, const Offset(170, 120));
    await drag.moveTo(const Offset(220, 120));
    expect(session.cursorModel.queued.last, const Offset(220, 120));
    await drag.up();
    expect(binding.changes, ['down left', 'up left']);

    final stationary = await tester.startGesture(start);
    await tester.pump(kLongPressTimeout);
    await stationary.up();
    expect(binding.changes.last, 'down left');
    await tester.pump(kLongPressTimeout + kPressTimeout);
    expect(binding.changes.skip(2), ['down left', 'up left']);

    final shortDrag = await tester.startGesture(start);
    await tester.pump(kLongPressTimeout);
    await shortDrag.moveTo(const Offset(260, 120));
    await shortDrag.up();
    await tester.tapAt(const Offset(300, 100));
    await tester.pump(const Duration(seconds: 1));
    expect(binding.changes.skip(4),
        ['down left', 'up left', 'down left', 'up left']);
    expect(session.cursorModel.queued.last, const Offset(300, 100));
    expect(session.cursorModel.queued, isNot(contains(const Offset(260, 120))));
  });

  testWidgets('Android cancellation and disposal discard deferred movement',
      (tester) async {
    input.peerPlatform = kPeerPlatformAndroid;
    await tester.pumpWidget(RawTouchGestureDetectorRegion(
      ffi: session,
      child: const ColoredBox(color: Color(0xff123456)),
    ));
    const start = Offset(100, 100);
    for (final end in ['cancel', 'blur', 'dispose']) {
      final drag = await tester.startGesture(start);
      await tester.pump(kLongPressTimeout);
      await drag.moveTo(const Offset(150, 100));
      if (end == 'cancel') {
        await drag.cancel();
      } else if (end == 'blur') {
        input.onWindowBlur();
        await drag.up();
        input.onWindowFocus();
      } else {
        await tester.pumpWidget(const SizedBox.shrink());
        await drag.up();
      }
      expect(binding.changes, ['down left', 'up left']);
      await tester.pump(const Duration(seconds: 1));
      expect(binding.changes, ['down left', 'up left']);
      expect(session.cursorModel.queued.toSet(), {start});
      binding.changes.clear();
    }
  });

  test('cancel and loss of focus end the current Android pan exactly once', () {
    input.peerPlatform = kPeerPlatformAndroid;
    const start = PointerPanZoomStartEvent(pointer: 9, position: Offset(45, 66));
    const end = PointerPanZoomEndEvent(pointer: 9, position: Offset(45, 66));
    input.onPointerPanZoomStart(start);
    input.onPointCancelImage(const PointerCancelEvent(pointer: 9));
    input.onPointerPanZoomEnd(end);
    expect(binding.pointerEvents, ['pan_start', 'pan_end']);
    input.onPointerPanZoomStart(start);
    input.onWindowBlur();
    input.onPointerPanZoomEnd(end);
    expect(binding.pointerEvents, ['pan_start', 'pan_end', 'pan_start', 'pan_end']);
  });

  test('touch coordinates include scrollbar offset, letterbox and display origin', () {
    const rect = Rect.fromLTWH(-1920, 50, 1920, 300);
    for (final dpr in [1.0, 1.5, 2.0]) {
      final canvas = CanvasCoords()
        ..size = const Size(800, 600)
        ..scrollStyle = ScrollStyle.scrollbar
        ..scale = 1 / dpr;
      final target = RemoteWindowCoords('same', Rect.zero, canvas, rect);
      const point = Offset(100, 300);
      expect(target.visibleRemotePoint(point), Offset(-1920 + 100 * dpr, 200));
      canvas.scrollX = 1 - 800 * dpr / 1920;
      final remote = target.visibleRemotePoint(point)!;
      expect(remote.dx, closeTo(-700 * dpr, 0.001));
      expect(remote.dy, closeTo(200, 0.001));
      expect(target.visibleRemotePoint(const Offset(100, 0)), isNull);
      expect(target.visibleRemotePoint(const Offset(800, 300)), isNull);
    }
  });

  test('only the same peer can receive a cross-display drag', () async {
    final other = _DragWindows();
    final canvas = CanvasCoords()
      ..scale = 2.0
      ..x = -20.0
      ..y = -40.0;
    RemoteWindowCoords window(String peer) => RemoteWindowCoords.fromJson(
        RemoteWindowCoords(peer, const Rect.fromLTWH(600, 0, 400, 600),
                canvas, const Rect.fromLTWH(-800, 25, 800, 600))
            .toJson());
    other.pending.complete([window('unrelated'), window('same')]);
    await other.refresh('same');
    expect(other.at(299, 50, 2), isNull);
    final sibling = other.at(300, 50, 2)!;
    expect(sibling.peerId, 'same');
    expect(sibling.toRemote(const Offset(20, 12)), const Offset(-780, 51));
    expect(other.at(500, 50, 2), isNull);
    other.clear();
    expect(other.at(300, 50, 2), isNull);
  });

  test('mixed DPI, fullscreen and monitors above or left use target units',
      () async {
    final windows = _DragWindows();
    RemoteWindowCoords tile(double x, double y, double ratio, Offset inset) =>
        RemoteWindowCoords.fromJson(RemoteWindowCoords(
                'same', Rect.fromLTWH(x, y, 600, 600),
                CanvasCoords()
                  ..frameRatio = ratio
                  ..inset = inset,
                const Rect.fromLTWH(0, 0, 600, 600))
            .toJson());
    windows.pending.complete([
      tile(-600, 0, 1.5, const Offset(2, 34)),
      tile(0, -600, 1.0, Offset.zero),
      tile(0, 600, 2.0, const Offset(2, 34)),
      tile(600, 0, 0, Offset.zero),
    ]);
    await windows.refresh('same');
    Offset? map(double x, double y, double ratio) =>
        windows.at(x, y, ratio)?.canvasPoint(
            Offset(x, y), ratio, const Offset(1, 32));
    expect(map(-150, 75, 2), const Offset(198, 66));
    expect(map(80, -160, 1.25), const Offset(100, 400));
    expect(map(180, 480, 1.5), const Offset(133, 26));
    expect(map(320, 24, 2), isNull);
  });

  test('layout-generated hover cannot release a held mouse button', () {
    press(kPrimaryMouseButton);
    input.onPointHoverImage(
        const PointerHoverEvent(kind: mouse, synthesized: true));
    expect(binding.changes, ['down left']);
    input.onPointUpImage(outside);
    expect(binding.changes, ['down left', 'up left']);
  });

  test('drag snapshots cannot finish into a newer or cancelled drag', () async {
    final windows = _DragWindows();
    final delayed = windows.pending;
    final first = windows.refresh('same');
    windows.pending = Completer<List<RemoteWindowCoords>>();
    final second = windows.refresh('same');
    RemoteWindowCoords tile(double x) => RemoteWindowCoords(
        'same', Rect.fromLTWH(x, 0, 200, 200), CanvasCoords(),
        const Rect.fromLTWH(0, 0, 200, 200));
    windows.pending.complete([tile(600)]);
    await second;
    delayed.complete([tile(-200)]);
    await first;
    expect(windows.at(-100, 10, 1), isNull);
    expect(windows.at(620, 10, 1), isNotNull);
    windows.pending = Completer<List<RemoteWindowCoords>>();
    final third = windows.refresh('same');
    windows.clear();
    windows.pending.complete([tile(600)]);
    await third;
    expect(windows.at(620, 10, 1), isNull);
  });

  test('cancel and loss of focus release once without reviving a drag', () {
    press(kSecondaryMouseButton);
    input.onPointCancelImage(const PointerCancelEvent(kind: mouse));
    input.onPointMoveImage(
        const PointerMoveEvent(kind: mouse, buttons: kSecondaryMouseButton));
    input.onPointUpImage(outside);
    press(kPrimaryMouseButton);
    input.onWindowBlur();
    input.onWindowBlur();
    input.onPointUpImage(outside);
    expect(binding.changes, ['down right', 'up right', 'down left', 'up left']);
  });
}
