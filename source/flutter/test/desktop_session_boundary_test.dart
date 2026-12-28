import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/file_manager_page.dart';
import 'package:flutter_hbb/desktop/pages/port_forward_page.dart';
import 'package:flutter_hbb/desktop/pages/port_forward_tab_page.dart';
import 'package:flutter_hbb/desktop/widgets/list_search_action_listener.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/generated_bridge.dart' show EventToUI;
import 'package:flutter_hbb/main.dart' show kWindowId, kWindowType;
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart' show FFI;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/utils/multi_window_manager.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

const _native = MethodChannel('mixin.one/flutter_multi_window');
const _messages = MethodChannel('mixin.one/flutter_multi_window_channel');
const _params = {'windowId': 42, 'id': 'fixture', 'isRDP': false};

class _Binding extends ClientBinding {
  final opened = <(SessionID, bool, String)>[];
  final closed = <SessionID>[];
  final folders = <String>[];
  Completer<void>? closing;

  @override
  int getDoubleClickTime({dynamic hint}) => 300;
  @override
  String mainGetAppNameSync({dynamic hint}) => 'Test';
  @override
  String mainGetEnv({required String key, dynamic hint}) =>
      key == 'DISABLE_RUSTDESK_RESTORE_WINDOW_POSITION' ? '1' : '';
  @override
  Future<int?> sessionGetTrackpadSpeed(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  String mainGetPeerOptionSync(
          {required String id, required String key, dynamic hint}) =>
      '';
  @override
  String mainGetUserDefaultOption({required String key, dynamic hint}) => '';
  @override
  bool mainGetUseTextureRender({dynamic hint}) => false;
  @override
  bool mainHasGpuTextureRender({dynamic hint}) => false;
  @override
  bool isDisableSettings({dynamic hint}) => false;
  @override
  bool isCustomClient({dynamic hint}) => false;
  @override
  bool isOutgoingOnly({dynamic hint}) => false;
  @override
  String mainGetPeerSync({required String id, dynamic hint}) =>
      '{"info":{"hostname":""}}';
  @override
  String? sessionGetCommonSync(
          {required SessionID sessionId,
          required String key,
          required String param,
          dynamic hint}) =>
      key == 'port_forwards'
          ? '{"port_forwards":[],"current_profile":true}'
          : null;
  @override
  Future<String> mainListCliTunnels({required String id, dynamic hint}) async =>
      '[]';
  @override
  bool sessionGetToggleOptionSync(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      false;

  @override
  String sessionAddSync({
    required SessionID sessionId,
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
    dynamic hint,
  }) {
    opened.add((sessionId, isRdp, loginMethod));
    return '';
  }

  @override
  Stream<EventToUI> sessionStart(
          {required SessionID sessionId, required String id, dynamic hint}) =>
      const Stream.empty();
  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {}
  @override
  Future<void> sessionClose(
      {required SessionID sessionId, dynamic hint}) async {
    closed.add(sessionId);
    await closing?.future;
  }

  @override
  Future<String> sessionGetPlatform(
          {required SessionID sessionId,
          required bool isRemote,
          dynamic hint}) async =>
      'Windows';
  @override
  Future<String> sessionReadLocalDirSync(
      {required SessionID sessionId,
      required String path,
      required bool showHidden,
      dynamic hint}) async {
    folders.add(path);
    return jsonEncode({'id': 0, 'path': path, 'entries': []});
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final calls = <String>[];
  late _Binding binding;
  setUp(() async {
    isTest = true;
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    desktopType = DesktopType.portForward;
    kWindowType = WindowType.PortForward;
    kWindowId = 42;
    calls.clear();
    messenger.setMockMethodCallHandler(_native, (call) async {
      calls.add(call.method);
      switch (call.method) {
        case 'isFullScreen':
        case 'isMaximized':
          return false;
        case 'getFrame':
          return {'x': 0.0, 'y': 0.0, 'width': 900.0, 'height': 640.0};
      }
      return null;
    });
    messenger.setMockMethodCallHandler(_messages, (call) async => false);
  });

  tearDown(() {
    rustDeskWinManager.setMethodHandler(null);
    kWindowId = null;
    kWindowType = null;
    desktopType = DesktopType.main;
    Get.delete<DesktopTabController>();
    gFFI.serverModel.dispose();
    Get.reset();
  });

  Future<void> mount(WidgetTester tester, Widget child) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: child,
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 550));
  }

  // Deliver the message without giving PageView a frame to discard old pages.
  Future<void> deliver(String method, Map<String, dynamic> args) async {
    final reply = Completer<ByteData?>();
    await messenger.handlePlatformMessage(
        _messages.name,
        _messages.codec.encodeMethodCall(MethodCall(method, {
          'fromWindowId': kMainWindowId,
          'arguments': jsonEncode(args),
        })),
        reply.complete);
    _messages.codec.decodeEnvelope((await reply.future)!);
  }

  for (final destroy in [false, true]) {
    testWidgets(
        'forwarding releases a retained page before a frame (destroy=$destroy)',
        (tester) async {
      await mount(tester, const PortForwardTabPage(params: _params));
      final original = binding.opened.single.$1;
      if (destroy) {
        await deliver('onDestroy', {});
      } else {
        final close = tester
            .widget<DesktopTab>(find.byType(DesktopTab))
            .onWindowCloseButton!;
        expect(await close(), isTrue);
      }
      expect(Get.find<DesktopTabController>().length, 0);
      final closedBeforeFrame = List.of(binding.closed);
      final registered = Get.isRegistered<FFI>(tag: 'pf_fixture');
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
      expect(closedBeforeFrame, [original]);
      expect(registered, isFalse);
      expect(binding.closed, [original]);
    });
  }

  testWidgets(
      'same frame replacement starts the requested mode and keeps its registration',
      (tester) async {
    await mount(tester, const PortForwardTabPage(params: _params));
    final old = binding.opened.single.$1;
    final tabs = Get.find<DesktopTabController>();
    binding.closing = Completer<void>();
    tabs.closeBy('fixture');
    await deliver(kWindowEventNewPortForward,
        {..._params, 'isRDP': true, 'loginMethod': 'request-approval'});
    await tester.pump();
    expect(binding.opened, hasLength(2),
        reason: 'RDP has its own native connection while TCP is closing');
    binding.closing!.complete();
    await tester.pump(const Duration(milliseconds: 500));
    final closedBeforeDispose = List.of(binding.closed);
    final registered = Get.find<FFI>(tag: 'pf_fixture').sessionId;
    final page = tester.widget<PortForwardPage>(find.byType(PortForwardPage));
    final current = identical(page, tabs.widget('fixture'));
    final started = binding.opened.length == 2 ? page.ffi.sessionId : null;
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.opened, hasLength(2));
    final replacement = binding.opened.last;
    expect(replacement.$1, isNot(old));
    expect(replacement.$2, isTrue);
    expect(replacement.$3, 'request-approval');
    expect(closedBeforeDispose, [old]);
    expect(registered, replacement.$1);
    expect(current, isTrue);
    expect(started, replacement.$1);
    expect(calls, isNot(contains('close')));
    expect(binding.closed, [old, replacement.$1]);
  });

  for (final rdp in [false, true]) {
    testWidgets('same-mode forwarding waits through retries (RDP=$rdp)',
        (tester) async {
      final params = {..._params, 'isRDP': rdp};
      await mount(tester, PortForwardTabPage(params: params));
      final old = binding.opened.single.$1;
      final tabs = Get.find<DesktopTabController>();
      binding.closing = Completer<void>();
      tabs.closeBy('fixture');
      await deliver(kWindowEventNewPortForward, params);
      await tester.pump();
      expect(binding.closed, [old]);
      expect(binding.opened, hasLength(1));
      expect(Get.isRegistered<FFI>(tag: 'pf_fixture'), isFalse);

      // Drop the waiting tab before its first timeout, then replace it twice.
      tabs.closeBy('fixture');
      await deliver(kWindowEventNewPortForward,
          {...params, 'loginMethod': 'request-approval'});
      await deliver(kWindowEventNewPortForward, params);
      await tester.pump();
      await tester.pump(const Duration(seconds: 4));
      await tester.pump();
      expect(tabs.length, 1);
      expect(tabs.pendingWindowClose, isNull);
      expect(binding.opened, hasLength(1));
      await tester.tap(find.widgetWithText(OutlinedButton, 'Retry'));
      await tester.pump();
      expect(binding.closed, [old], reason: 'join the pending native close');
      expect(binding.opened, hasLength(1));
      binding.closing!.complete();
      await tester.pump();
      await tester.pump();
      expect(binding.opened, hasLength(2));
      final current = Get.find<FFI>(tag: 'pf_fixture').sessionId;
      expect(current, isNot(old));
      expect(binding.opened.last, (current, rdp, 'request-approval'));
      expect(calls, isNot(contains('close')));
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
      expect(binding.closed, [old, current]);
    });
  }

  testWidgets('retry closes only the failed forwarding UUID before attaching',
      (tester) async {
    await mount(tester, const PortForwardTabPage(params: _params));
    final old = binding.opened.single.$1;
    final tabs = Get.find<DesktopTabController>();
    binding.closing = Completer<void>();
    tabs.closeBy('fixture');
    await deliver(kWindowEventNewPortForward, _params);
    await tester.pump();
    binding.closing!.completeError(StateError('reply lost'));
    await tester.pump();
    await tester.pump();
    expect(binding.opened, hasLength(1));
    binding.closing = Completer<void>();
    await tester.tap(find.widgetWithText(OutlinedButton, 'Retry'));
    await tester.pump();
    expect(binding.closed, [old, old]);
    expect(binding.opened, hasLength(1));
    binding.closing!.complete();
    await tester.pump();
    await tester.pump();
    expect(binding.opened, hasLength(2));
    final current = Get.find<FFI>(tag: 'pf_fixture').sessionId;
    expect(current, isNot(old));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, [old, old, current]);
  });

  testWidgets('a new tab during window cleanup prevents hiding the window',
      (tester) async {
    await mount(tester, const PortForwardTabPage(params: _params));
    final tabs = Get.find<DesktopTabController>();
    binding.closing = Completer<void>();
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final result = close();
    await deliver(kWindowEventNewPortForward, {..._params, 'id': 'next'});
    await tester.pump();
    expect(binding.opened, hasLength(2),
        reason: 'a different peer can connect immediately');
    binding.closing!.complete();
    await tester.pump(const Duration(milliseconds: 200));
    final closedBeforeDispose = List.of(binding.closed);
    final selected = tabs.state.value.selectedTabInfo.key;
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(await result, isFalse);
    expect(selected, 'next');
    expect(closedBeforeDispose, [binding.opened.first.$1]);
    expect(binding.closed.toSet(), hasLength(2));
  });

  testWidgets(
      'removing one forwarding page preserves its neighbor and waits for cleanup',
      (tester) async {
    await mount(tester, const PortForwardTabPage(params: _params));
    final tabs = Get.find<DesktopTabController>();
    await deliver(kWindowEventNewPortForward, {..._params, 'id': 'sibling'});
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 200));
    final first = binding.opened.first.$1;
    final second = binding.opened.last.$1;
    binding.closing = Completer<void>();
    tabs.closeBy('fixture');
    await tester.idle();
    final releases = List.of(binding.closed);
    await tester.pump();
    final selected = tabs.state.value.selectedTabInfo.page as PortForwardPage;
    final stillSelected = selected.ffi.sessionId;
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final result = close();
    await tester.idle();
    final pending = tabs.pendingWindowClose;
    binding.closing!.complete();
    await tester.pump();
    expect(await result, isTrue);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(releases, [first]);
    expect(stillSelected, second);
    expect(pending, isNotNull);
    expect(tabs.pendingWindowClose, isNull);
    expect(binding.closed, [first, second]);
    expect(binding.opened, hasLength(2));
  });

  testWidgets(
      'a slow release cannot block closing or release a later page twice',
      (tester) async {
    await mount(tester, const PortForwardTabPage(params: _params));
    final tabs = Get.find<DesktopTabController>();
    binding.closing = Completer<void>();
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final result = close();
    await tester.idle();
    final pending = tabs.pendingWindowClose;
    await tester.pump(const Duration(seconds: 4));
    expect(await result, isTrue);
    expect(tabs.pendingWindowClose, isNull);
    await deliver(kWindowEventNewPortForward, {..._params, 'isRDP': true});
    await tester.pump();
    binding.closing!.complete();
    await tester.pump(const Duration(milliseconds: 200));
    final registered = Get.find<FFI>(tag: 'pf_fixture').sessionId;
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(pending, isNotNull);
    expect(registered, binding.opened.last.$1);
    expect(binding.closed, binding.opened.map((s) => s.$1));
  });

  Future<FileController> drives(WidgetTester tester) async {
    await tester.binding.setSurfaceSize(const Size(1280, 720));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    final pane = gFFI.fileModel.localController;
    pane.options.value.isWindows = true;
    pane.directory.value = FileDirectory()
      ..path = '/'
      ..entries = [
        for (final letter in ['C', 'D', 'E'])
          Entry()
            ..entryType = 3
            ..name = '$letter:'
            ..path = '/$letter:',
      ];
    await mount(tester, Scaffold(body: FileManagerView(pane, gFFI)));
    final listener = tester.widget<ListSearchActionListener>(
        find.byType(ListSearchActionListener));
    listener.node.requestFocus();
    await tester.pump();
    return pane;
  }

  for (final prefix in [false, true]) {
    testWidgets(
        'browse a drive without selecting it for transfer (prefix=$prefix)',
        (tester) async {
      final pane = await drives(tester);
      if (prefix) {
        await tester.sendKeyEvent(LogicalKeyboardKey.keyD, character: 'd');
      } else {
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
      }
      await tester.pump();
      expect(pane.selectedItems.items, isEmpty);
      await tester.sendKeyEvent(
          prefix ? LogicalKeyboardKey.numpadEnter : LogicalKeyboardKey.enter);
      await tester.pumpAndSettle();
      expect(binding.folders, ['D:\\']);
      expect(pane.selectedItems.items, isEmpty);
    });
  }

  testWidgets('refresh removes a vanished drive from keyboard navigation',
      (tester) async {
    final pane = await drives(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.end);
    await tester.pump();
    pane.directory.value = FileDirectory()..path = '/';
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pump();
    expect(binding.folders, isEmpty);
  });

  testWidgets('select all drops drive focus and never opens the drive',
      (tester) async {
    final pane = await drives(tester);
    await tester.sendKeyEvent(LogicalKeyboardKey.home);
    await tester.pump();
    final row = tester.widget<Container>(find.byKey(const ValueKey('C:')));
    final highlight = (row.decoration as BoxDecoration).color;
    await tester.sendKeyDownEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.keyA);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.controlLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pump();
    expect(highlight, MyTheme.button);
    expect(pane.selectedItems.items, isEmpty);
    expect(binding.folders, isEmpty);
  });

  testWidgets('directory navigation keeps the normal selection',
      (tester) async {
    final pane = await drives(tester);
    final folder = Entry()
      ..entryType = 1
      ..name = 'notes'
      ..path = 'D:\\notes';
    pane.directory.value = FileDirectory()
      ..path = 'D:\\'
      ..entries = [folder];
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await tester.pump();
    expect(pane.selectedItems.items, [folder]);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pumpAndSettle();
    expect(binding.folders, ['D:\\notes']);
    expect(pane.selectedItems.items, isEmpty);
  });
}
