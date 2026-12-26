import 'dart:convert';
import 'dart:math' show Point;
import 'dart:ui' show Offset, PointerDeviceKind, Rect, Size;

import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart' show DialogBuilder, OverlayDialogManager, SessionID;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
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
  final moves = <(String, String)>[];

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    final event = jsonDecode(msg);
    if ((event['type'] ?? '') == '') {
      moves.add((event['x'] as String, event['y'] as String));
    }
    if (event['type'] == 'down' || event['type'] == 'up') {
      changes.add('${event['type']} ${event['buttons']}');
    }
  }

  @override
  String mainGetBuildinOption({required String key, dynamic hint}) => '';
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
          bool forceGlobal = false}) async =>
      null;
}

class _Cursor extends Fake implements CursorModel {
  @override
  bool isPeerControlProtected = false;
  @override
  bool gotMouseControl = true;
}

class _Canvas extends Fake implements CanvasModel {
  @override
  double x = 0;
  @override
  double y = 0;
  @override
  double get scale => 1;
  @override
  double get scrollX => 0;
  @override
  double get scrollY => 0;
  @override
  ScrollStyle get scrollStyle => ScrollStyle.scrollauto;
  @override
  Size get size => const Size(640, 480);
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
  bool get keyboard => true;
  @override
  Rect get rect => const Rect.fromLTWH(0, 0, 1920, 1080);
}

class _PhysicalInput extends InputModel {
  _PhysicalInput(FFI session) : super(WeakReference(session));
  @override
  bool get isViewOnly => false;
  @override
  String get peerPlatform => 'Linux';
}

class _Session extends Fake implements FFI {
  @override
  final _Canvas canvasModel = _Canvas();
  @override
  final FfiModel ffiModel = _Display();
  @override
  final String id = 'mouse-test';
  @override
  final SessionID sessionId = const Uuid().v4obj();
  @override
  final _Cursor cursorModel = _Cursor();
  @override
  ConnType connType = ConnType.defaultConn;
}

class _Input extends InputModel {
  _Input(FFI session) : super(WeakReference(session));
  @override
  bool get isViewOnly => false;
  @override
  bool get useEdgeScroll => false;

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
  });
  tearDown(() => input.disposeRelativeMouseMode());

  const mouse = PointerDeviceKind.mouse;
  void press(int button) => input.onPointDownImage(
      PointerDownEvent(
          kind: mouse, buttons: button, position: const Offset(8, 8)));
  const outside = PointerUpEvent(kind: mouse, position: Offset(-30, 8));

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
    physical.onDisplayOriginChanged(1920, 0);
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
