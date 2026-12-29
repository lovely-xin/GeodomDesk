import 'dart:async';
import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/mobile/pages/terminal_page.dart';

import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/generated_bridge.dart' show EventToUI;
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_hbb/models/terminal_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  int closes = 0;

  @override
  bool isDisableSettings({dynamic hint}) => false;

  final sent = <String>[];
  late Completer<void> firstReply;
  final actions = <String>[];
  Completer<void>? closing;

  @override
  Future<void> sessionSendTerminalInput({
    required SessionID sessionId,
    required int terminalId,
    required String data,
    dynamic hint,
  }) async {
    sent.add(data);
    if (sent.length == 1) await firstReply.future;
  }

  @override
  String sessionAddSync(
          {required SessionID sessionId,
          required String id,
          required bool isFileTransfer,
          required bool isViewCamera,
          required bool isPortForward,
          required bool isRdp,
          required bool isTerminal,
          required String switchUuid,
          required bool forceRelay,
          required String password,
          required bool isSharedPassword,
          String? connToken,
          required String loginMethod,
          dynamic hint}) =>
      '';
  @override
  Stream<EventToUI> sessionStart(
          {required SessionID sessionId, required String id, dynamic hint}) =>
      const Stream.empty();
  @override
  Future<void> sessionClose(
      {required SessionID sessionId, dynamic hint}) async {
    closes++;
    await closing?.future;
  }

  @override
  Future<int?> sessionGetTrackpadSpeed(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  bool mainGetUseTextureRender({dynamic hint}) => false;
  @override
  bool mainHasGpuTextureRender({dynamic hint}) => false;
  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    final type = jsonDecode(msg)['type'];
    if (type == 'down' || type == 'up') actions.add(type);
  }

  @override
  Future<void> sessionHandleFlutterKeyEvent(
      {required SessionID sessionId,
      required String character,
      required int usbHid,
      required int lockModes,
      required bool downOrUp,
      dynamic hint}) async {
    actions.add(downOrUp ? 'keyDown' : 'keyUp');
  }
}

void main() {
  final binding = _Binding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  FFI mobileView() {
    final previous = isMobile;
    isMobile = true;
    addTearDown(() => isMobile = previous);
    // The Linux test VM also reports isDesktop. Skip its texture plugin.
    return FFI(null)..textureModel.beginWindowTransfer();
  }

  Future<void> openMobileTerminal(WidgetTester tester) async {
    final previous = isMobile;
    isMobile = true;
    addTearDown(() => isMobile = previous);
    binding.closes = 0;
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: const Scaffold(body: Text('Home')),
    ));
    unawaited(globalKey.currentState!.push(MaterialPageRoute<void>(
      builder: (_) => const TerminalPage(
        id: 'terminal',
        password: null,
        isSharedPassword: false,
      ),
    )));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.text('Connecting...'), findsOneWidget);
  }

  Future<void> expectTerminalClosed(WidgetTester tester) async {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pump();
    expect(find.byType(TerminalPage), findsNothing);
    expect(find.text('Home'), findsOneWidget);
    expect(gFFI.terminalModels, isEmpty);
    expect(binding.closes, 1);
  }

  testWidgets('cancel a mobile terminal from a cold start', (tester) async {
    await openMobileTerminal(tester);
    await tester.tap(find.text('Cancel'));
    await expectTerminalClosed(tester);
  });

  testWidgets('mobile terminal back requires confirmation', (tester) async {
    await openMobileTerminal(tester);
    gFFI.dialogManager.dismissAll();
    await tester.pump();
    await globalKey.currentState!.maybePop();
    await tester.pump();
    await tester.tap(find.text('Cancel'));
    await tester.pump();
    expect(binding.closes, 0);
    expect(find.byType(TerminalPage), findsOneWidget);
    await globalKey.currentState!.maybePop();
    await tester.pump();
    await tester.tap(find.text('OK'));
    await expectTerminalClosed(tester);
  });

  testWidgets('mobile shell exit returns home exactly once', (tester) async {
    await openMobileTerminal(tester);
    gFFI.dialogManager.dismissAll();
    gFFI.routeTerminalResponse({
      'terminal_id': 0,
      'type': 'closed',
      'exit_code': 0,
    });
    await expectTerminalClosed(tester);
  });

  testWidgets('a replaced terminal cannot send to or dismiss its successor',
      (tester) async {
    await openMobileTerminal(tester);
    final old = gFFI.terminalModels[0]!;
    final cancel = gFFI.dialogManager.sessionCancel();
    unawaited(globalKey.currentState!.pushReplacement<void, void>(
        MaterialPageRoute<void>(
      builder: (_) => const TerminalPage(
        id: 'terminal',
        password: null,
        isSharedPassword: false,
      ),
    )));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pump();
    final active = gFFI.terminalModels[0];
    expect(active, isNotNull);
    expect(active, isNot(same(old)));
    expect(old.terminal.onOutput, isNull);
    cancel();
    await tester.pump();
    expect(binding.closes, 1);
    expect(gFFI.terminalModels[0], same(active));
    expect(find.text('Connecting...'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    await tester.pump();
    expect(find.text('Home'), findsOneWidget);
    expect(binding.closes, 2);
  });

  testWidgets('relative mouse state resets on every mobile close',
      (tester) async {
    final view = mobileView()..start('A');
    await view.close();
    view.start('B');
    await tester.pump();
    expect(view.sessionReady, isTrue);
    final input = view.inputModel;
    // Seed the enabled state without invoking the host's pointer lock.
    input.relativeMouseMode.value = true;
    await tester.pump();
    final observed = stateGlobal.relativeMouseModeState['B'];
    await view.close();
    view.start('C');
    await tester.pump();
    expect(input.relativeMouseMode.value, isFalse);
    expect(observed, isTrue);
    expect(stateGlobal.relativeMouseModeState, isNot(contains('B')));
    await view.close();
  });

  testWidgets('IME and helper resize preserve touch coordinates and manual pan',
      (tester) async {
    final view = mobileView()..start('A');
    await tester.pump();
    final canvas = view.canvasModel;
    final cursor = view.cursorModel;
    const bar = Rect.fromLTWH(0, 0, 360, 40);
    canvas.update(7, 9, 1.5);
    cursor.keyHelpToolsVisibilityChanged(bar, true,
        viewport: const Size(360, 420));
    expect(canvas.size, const Size(360, 380));
    expect(canvas.getAdjustY(), 40);
    canvas.panY(20);
    final panned = canvas.y;
    cursor.keyHelpToolsVisibilityChanged(bar, true,
        viewport: const Size(360, 250));
    expect(canvas.size, const Size(360, 210));
    cursor.keyHelpToolsVisibilityChanged(
        const Rect.fromLTWH(0, 0, 360, 70), true,
        viewport: const Size(360, 250));
    expect(canvas.getAdjustY(), 70);
    expect(canvas.size, const Size(360, 180));
    expect(canvas.y, panned);

    cursor.keyHelpToolsVisibilityChanged(null, false);
    cursor.keyHelpToolsVisibilityChanged(bar, true,
        viewport: const Size(360, 420));
    await tester.pump(const Duration(milliseconds: 110));
    expect(canvas.getSize(), const Size(360, 380));
    cursor.keyHelpToolsVisibilityChanged(null, false);
    await tester.pump(const Duration(milliseconds: 110));
    expect(canvas.getAdjustY(), 0);
    expect((canvas.x, canvas.y, canvas.scale), (7.0, 9.0, 1.5));
    await view.close();
  });

  testWidgets('replacing a mobile view cancels its keyboard restore',
      (tester) async {
    final view = mobileView()..start('A');
    final canvas = view.canvasModel;
    const tools = Rect.fromLTWH(0, 0, 80, 30);
    canvas
      ..setLocked(true)
      ..panX(70);
    view.cursorModel
      ..keyHelpToolsVisibilityChanged(tools, true)
      ..keyHelpToolsVisibilityChanged(null, false);
    view.start('B');
    await tester.pump();
    expect(view.sessionReady, isTrue);
    canvas.panX(4);
    await tester.pump(const Duration(milliseconds: 110));
    expect((canvas.locked, canvas.x), (false, 4.0));
    view.cursorModel.keyHelpToolsVisibilityChanged(tools, true);
    canvas.panY(8);
    await view.close();
    expect(view.cursorModel.lastKeyboardIsVisible, isFalse);
    expect(view.cursorModel.keyHelpToolsRectToAdjustCanvas, isNull);
    expect(canvas.isMobileCanvasChanged, isFalse);
  });

  for (final replace in [false, true]) {
    testWidgets('delayed releases on mobile close (replace=$replace)',
        (tester) async {
      final view = mobileView()..start('A');
      final input = view.inputModel;
      binding.actions.clear();
      final apps = input.onMobileApps();
      final key = input.onMobileVolumeUp();
      expect(binding.actions, ['down', 'keyDown']);
      binding.closing = Completer<void>();
      final closing = view.close();
      if (replace) {
        view.start('A');
        binding.closing!.complete();
        await tester.pump();
        expect(view.sessionReady, isTrue);
      }
      await tester.pump(const Duration(milliseconds: 501));
      await Future.wait([apps, key]);
      if (!replace) binding.closing!.complete();
      await closing;
      binding.closing = null;
      expect(binding.actions, [
        'down',
        'keyDown',
        if (!replace) ...['keyUp', 'up']
      ]);
      if (replace) await view.close();
    });
  }

  for (final state in ['open', 'disposed', 'closed']) {
    testWidgets('buffered input resumes only if still open ($state)',
        (tester) async {
      binding.sent.clear();
      binding.firstReply = Completer<void>();
      final model = TerminalModel(FFI(null));
      addTearDown(model.dispose);
      await model.sendVirtualKey('a');
      await model.sendVirtualKey('b');
      model.handleTerminalResponse(
          {'type': 'opened', 'terminal_id': 0, 'success': true});
      final paste = model.pasteText('cd');
      final enter = model.sendVirtualKey('\r');
      await tester.pump();
      expect(binding.sent, ['a']);
      if (state == 'disposed') model.dispose();
      if (state == 'closed') {
        model.handleTerminalResponse(
            {'type': 'closed', 'terminal_id': 0, 'exit_code': 0});
      }
      binding.firstReply.complete();
      await tester.pump();
      await Future.wait([paste, enter]);
      expect(binding.sent, [
        'a',
        if (state == 'open') ...['b', 'cd', '\r'],
      ]);
    });
  }

  testWidgets('live input waits for an in-flight paste without replaying it',
      (tester) async {
    binding.sent.clear();
    binding.firstReply = Completer<void>();
    final model = TerminalModel(FFI(null));
    addTearDown(model.dispose);
    const opened = {'type': 'opened', 'terminal_id': 0, 'success': true};
    model.handleTerminalResponse(opened);
    final paste = model.pasteText('abc');
    final key = model.sendVirtualKey('d');
    model.handleTerminalResponse(opened);
    final enter = model.sendVirtualKey('\r');
    await tester.pump();
    expect(binding.sent, ['abc']);
    binding.firstReply.complete();
    await tester.pump();
    await Future.wait([paste, key, enter]);
    expect(binding.sent, ['abc', 'd', '\r']);
  });

  testWidgets('overflow rejects a whole queued paste and its trailing Enter',
      (tester) async {
    binding.sent.clear();
    binding.firstReply = Completer<void>();
    final model = TerminalModel(FFI(null));
    addTearDown(model.dispose);
    await model.sendVirtualKey('a');
    await model.pasteText('b' * (4 * 1024 * 1024));
    await model.sendVirtualKey('\r');
    model.handleTerminalResponse(
        {'type': 'opened', 'terminal_id': 0, 'success': true});
    binding.firstReply.complete();
    await tester.pump();
    expect(binding.sent, ['a']);
    await model.sendVirtualKey('c');
    expect(binding.sent, ['a', 'c']);
  });

  testWidgets('a failed send discards the rest of the command and allows retry',
      (tester) async {
    binding.sent.clear();
    binding.firstReply = Completer<void>();
    final model = TerminalModel(FFI(null));
    addTearDown(model.dispose);
    model.handleTerminalResponse(
        {'type': 'opened', 'terminal_id': 0, 'success': true});
    final first = model.sendVirtualKey('a');
    final paste = model.pasteText('bc');
    final enter = model.sendVirtualKey('\r');
    binding.firstReply.completeError(StateError('send failed'));
    await tester.pump();
    await Future.wait([first, paste, enter]);
    expect(binding.sent, ['a']);
    await model.sendVirtualKey('d');
    expect(binding.sent, ['a', 'd']);
  });
}
