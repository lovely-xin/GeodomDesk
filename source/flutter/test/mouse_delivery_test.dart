import 'dart:convert';
import 'dart:math' show Point;
import 'dart:ui' show Offset, PointerDeviceKind;

import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_hbb/common.dart' show SessionID;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:uuid/uuid.dart';

class _Binding extends Fake implements RustdeskImpl {
  final changes = <String>[];

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    final event = jsonDecode(msg);
    if (event['type'] == 'down' || event['type'] == 'up') {
      changes.add('${event['type']} ${event['buttons']}');
    }
  }

  @override
  String mainGetBuildinOption({required String key, dynamic hint}) => '';
}

class _Cursor extends Fake implements CursorModel {
  @override
  bool isPeerControlProtected = false;
  @override
  bool gotMouseControl = true;
}

class _Session extends Fake implements FFI {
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
      PointerDownEvent(kind: mouse, buttons: button, position: const Offset(8, 8)));
  const outside = PointerUpEvent(kind: mouse, position: Offset(-30, 8));

  test('only a matching release can finish a drag beyond the image', () {
    for (final button in [kPrimaryMouseButton, kSecondaryMouseButton, kMiddleMouseButton]) {
      press(button);
      session.cursorModel.isPeerControlProtected = true;
      input.onPointUpImage(outside);
      input.onPointUpImage(outside);
      session.cursorModel.isPeerControlProtected = false;
    }
    expect(binding.changes, [
      'down left', 'up left', 'down right', 'up right', 'down wheel', 'up wheel',
    ]);
  });

  test('cancel and loss of focus release once without reviving a drag', () {
    press(kSecondaryMouseButton);
    input.onPointCancelImage(const PointerCancelEvent(kind: mouse));
    input.onPointMoveImage(const PointerMoveEvent(kind: mouse, buttons: kSecondaryMouseButton));
    input.onPointUpImage(outside);
    press(kPrimaryMouseButton);
    input.onWindowBlur();
    input.onWindowBlur();
    input.onPointUpImage(outside);
    expect(binding.changes, ['down right', 'up right', 'down left', 'up left']);
  });
}
