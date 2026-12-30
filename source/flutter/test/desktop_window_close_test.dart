import 'dart:async';
import 'dart:convert';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/file_manager_tab_page.dart';
import 'package:flutter_hbb/desktop/pages/port_forward_page.dart';
import 'package:flutter_hbb/desktop/pages/port_forward_tab_page.dart';
import 'package:flutter_hbb/desktop/pages/terminal_connection_manager.dart';
import 'package:flutter_hbb/desktop/pages/terminal_tab_page.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/generated_bridge.dart' show EventToUI;
import 'package:flutter_hbb/main.dart'
    show kWindowId, kWindowType, showSessionWindow;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/utils/multi_window_manager.dart';
import 'package:flutter_test/flutter_test.dart' hide isLinux;
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

const _native = MethodChannel('mixin.one/flutter_multi_window');
const _messages = MethodChannel('mixin.one/flutter_multi_window_channel');

class _DesktopBinding extends ClientBinding {
  final stoppedEvents = <String>[];

  @override
  Future<void> stopGlobalEventStream(
      {required String appType, dynamic hint}) async {
    stoppedEvents.add(appType);
  }

  final sessions = <(String, bool, String)>[];
  final savedPrefs = <String>[];
  final positions = <String, LastWindowPosition>{};
  String startupFrame = '';

  @override
  String mainGetPeerFlutterOptionSync(
          {required String id, required String k, dynamic hint}) =>
      startupFrame;
  @override
  void mainSetPeerFlutterOptionSync(
      {required String id,
      required String k,
      required String v,
      dynamic hint}) {
    positions[id] = LastWindowPosition.loadFromString(v)!;
  }

  @override
  int getDoubleClickTime({dynamic hint}) => 300;
  @override
  Future<String> sessionGetPlatform({
    required SessionID sessionId,
    required bool isRemote,
    dynamic hint,
  }) async =>
      'Linux';
  @override
  Future<void> sessionPeerOption({
    required SessionID sessionId,
    required String name,
    required String value,
    dynamic hint,
  }) async =>
      savedPrefs.add(name);

  final closed = <SessionID>[];
  final shellsClosed = <int>[];
  Completer<void>? closing;
  Completer<void>? closingShell;
  bool persistent = false;
  bool confirm = true;

  @override
  String mainGetAppNameSync({dynamic hint}) => 'Test';
  @override
  String mainGetEnv({required String key, dynamic hint}) =>
      key == 'DISABLE_RUSTDESK_RESTORE_WINDOW_POSITION' && startupFrame.isEmpty
          ? '1'
          : '';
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

  bool currentProfile = true;
  String cliSnapshot = '[]';
  final rules = <List<Object>>[];
  final edits = <int>[];
  @override
  String? sessionGetCommonSync(
      {required SessionID sessionId,
      required String key,
      required String param,
      dynamic hint}) {
    if (key != 'port_forwards') return null;
    return jsonEncode({'port_forwards': rules, 'current_profile': currentProfile});
  }

  @override
  Future<void> sessionAddPortForward(
      {required SessionID sessionId,
      required int localPort,
      required String remoteHost,
      required int remotePort,
      dynamic hint}) async {
    edits.add(localPort);
  }

  @override
  Future<void> sessionRemovePortForward(
      {required SessionID sessionId, required int localPort, dynamic hint}) async {
    edits.add(localPort);
    rules.removeWhere((rule) => rule.first == localPort);
    if (!currentProfile) throw StateError('Profile changed');
  }

  @override
  Future<String> mainListCliTunnels({required String id, dynamic hint}) async =>
      cliSnapshot;
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == kOptionEnableConfirmClosingTabs && !confirm ? 'N' : '';
  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {}
  @override
  bool sessionGetToggleOptionSync(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      arg == kOptionTerminalPersistent && persistent;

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
      dynamic hint}) {
    sessions.add((id, isRdp, loginMethod));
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
  Future<void> sessionOpenTerminal(
      {required SessionID sessionId,
      required int terminalId,
      required int rows,
      required int cols,
      dynamic hint}) async {}
  @override
  Future<void> sessionCloseTerminal(
      {required SessionID sessionId,
      required int terminalId,
      dynamic hint}) async {
    shellsClosed.add(terminalId);
    await closingShell?.future;
  }

  @override
  Future<void> sessionClose(
      {required SessionID sessionId, dynamic hint}) async {
    closed.add(sessionId);
    await closing?.future;
  }
}

Future<void> _deliver(WidgetTester tester, String method, Object args) async {
  final reply = Completer<ByteData?>();
  await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
      _messages.name,
      _messages.codec.encodeMethodCall(MethodCall(method, {
        'fromWindowId': kMainWindowId,
        'arguments': jsonEncode(args),
      })),
      reply.complete);
  _messages.codec.decodeEnvelope((await reply.future)!);
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 120));
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final native = <MethodCall>[];
  final messages = <MethodCall>[];
  late _DesktopBinding binding;
  var nextId = 10;
  var failClose = false;
  int? unavailableId;
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;

  setUp(() async {
    isTest = true;
    binding = _DesktopBinding();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    kWindowId = 42;
    native.clear();
    messages.clear();
    failClose = false;
    unavailableId = null;
    messenger.setMockMethodCallHandler(_native, (call) async {
      native.add(call);
      switch (call.method) {
        case 'createWindow':
          return nextId++;
        case 'isFullScreen':
        case 'isMaximized':
          return false;
        case 'getFrame':
          return {'x': 0.0, 'y': 0.0, 'width': 900.0, 'height': 640.0};
        case 'close':
          if (failClose || call.arguments == unavailableId) {
            throw PlatformException(code: 'unavailable');
          }
      }
      return null;
    });
    messenger.setMockMethodCallHandler(_messages, (call) async {
      messages.add(call);
      return false;
    });
  });

  tearDown(() {
    rustDeskWinManager.setMethodHandler(null);
    rustDeskWinManager.clearWindowType(WindowType.Terminal);
    rustDeskWinManager.clearWindowType(WindowType.RemoteDesktop);
    rustDeskWinManager.getActiveWindows().clear();
    kWindowId = null;
    kWindowType = null;
    desktopType = DesktopType.main;
    Get.delete<DesktopTabController>();
    gFFI.serverModel.dispose();
    Get.reset();
  });

  test('new desktop restores one peer frame in native display order', () async {
    const screens = MethodChannel('flutter/windowsize');
    const area = [0.0, 0.0, 1660.0, 1060.0];
    messenger.setMockMethodCallHandler(screens, (_) async => [
          {'frame': area, 'visibleFrame': area, 'scaleFactor': 1.0},
        ]);
    addTearDown(() => messenger.setMockMethodCallHandler(screens, null));
    binding.startupFrame =
        '{"width":1180,"height":790,"offsetWidth":260,"offsetHeight":160}';

    await showSessionWindow(WindowType.RemoteDesktop, 42, {'id': 'peer'});
    expect(native.map((c) => c.method),
        isLinux ? ['show', 'setFrame'] : ['setFrame', 'show']);
    expect(native.singleWhere((c) => c.method == 'setFrame').arguments, {
      'windowId': 42,
      'left': 260.0,
      'top': 160.0,
      'width': 1180.0,
      'height': 790.0,
    });

    native.clear();
    await showSessionWindow(WindowType.RemoteDesktop, 43,
        {'id': 'peer', 'screen_rect': {'l': 0, 't': 0, 'r': 1920, 'b': 1080}});
    expect(native.map((c) => c.method), ['show']);

    // The display that previously held this window has been unplugged.
    native.clear();
    binding.startupFrame =
        '{"width":1180,"height":790,"offsetWidth":-1460,"offsetHeight":160}';
    await showSessionWindow(WindowType.RemoteDesktop, 44, {'id': 'peer'});
    expect(native.map((c) => c.method),
        isLinux ? ['show', 'center'] : ['center', 'show']);
  });

  test('saved frames accept whole pixels and reject invalid JSON', () {
    final frame = LastWindowPosition.loadFromString(
        '{"width":1920,"height":1080,"offsetWidth":11200,"offsetHeight":-1080}');
    expect(frame?.width, 1920);
    expect(frame?.offsetWidth, 11200);
    expect(frame?.offsetHeight, -1080);
    expect(LastWindowPosition.loadFromString('invalid'), isNull);
  });

  testWidgets('shutdown skips a failed window and retries only that window',
      (tester) async {
    final ids = <int>[];
    for (var i = 0; i < 3; i++) {
      final id = nextId;
      await rustDeskWinManager.moveTabToNewWindow(
          1, 'peer_$i', 'session_$i', WindowType.RemoteDesktop);
      ids.add(id);
    }
    var reads = 0;
    messenger.setMockMethodCallHandler(_messages, (call) async {
      if (call.method == kWindowEventGetRemoteList) {
        return 'peer_${reads++},';
      }
      return false;
    });
    final calls = native.where((item) => item.method == 'close');
    unavailableId = ids[1];
    final closing = rustDeskWinManager.closeAllSubWindows();
    await tester.pumpAndSettle();
    await closing;
    expect(calls.map((item) => item.arguments), ids);
    expect(rustDeskWinManager.getActiveWindows(), {ids[1]});
    expect(binding.stoppedEvents,
        [subWindowEventChannel(ids.first), subWindowEventChannel(ids.last)]);
    expect(binding.positions.keys, ['peer_0', 'peer_1', 'peer_2']);
    expect(binding.positions.values.map((pos) => pos.width), everyElement(900));

    unavailableId = null;
    final retry = rustDeskWinManager.closeAllSubWindows();
    await tester.pumpAndSettle();
    await retry;
    expect(calls.map((item) => item.arguments), [...ids, ids[1]]);
    expect(rustDeskWinManager.getActiveWindows(), isEmpty);
    expect(binding.stoppedEvents.last, subWindowEventChannel(ids[1]));
    expect(binding.stoppedEvents.toSet(), ids.map(subWindowEventChannel).toSet());
  });

  testWidgets('hiding a reusable remote window keeps its global events',
      (tester) async {
    final id = nextId;
    await rustDeskWinManager.moveTabToNewWindow(
        1, 'peer_A', 'session_A', WindowType.RemoteDesktop);
    await rustDeskWinManager.unregisterActiveWindow(id);
    await tester.pump(Duration.zero);
    expect(binding.stoppedEvents, isEmpty);
    await rustDeskWinManager.registerActiveWindow(id);
    expect(binding.stoppedEvents, isEmpty);
  });

  testWidgets('each hidden terminal retires once while main stays open',
      (tester) async {
    await rustDeskWinManager.registerActiveWindow(kMainWindowId);
    for (var n = 0; n < 4; n++) {
      final window = await rustDeskWinManager.newTerminal('peer_A');
      final id = window.windowId;
      await rustDeskWinManager.unregisterActiveWindow(id);
      await rustDeskWinManager.unregisterActiveWindow(id);
      expect(native.where((c) => c.method == 'close' && c.arguments == id),
          isEmpty);
      await tester.pump(Duration.zero);
      final releases = native.where((c) =>
          c.method == 'setPreventClose' &&
          c.arguments['windowId'] == id &&
          c.arguments['setPreventClose'] == false);
      expect(releases, hasLength(1));
      expect(native.where((c) => c.method == 'close' && c.arguments == id),
          hasLength(1));
      expect(rustDeskWinManager.getActiveWindows(), {kMainWindowId});
    }
    expect(messages, isEmpty, reason: 'never query previously hidden engines');
  });

  testWidgets('a failed native close is retried and shared with shutdown',
      (tester) async {
    final previous = await rustDeskWinManager.newTerminal('test');
    failClose = true;
    await rustDeskWinManager.unregisterActiveWindow(previous.windowId);
    await tester.pump(Duration.zero);
    failClose = false;
    final retry = rustDeskWinManager.closeAllSubWindows();
    await tester.pump(Duration.zero);
    await retry;
    expect(native.where((c) => c.method == 'close'), hasLength(2));
    final next = await rustDeskWinManager.newTerminal('test');
    await rustDeskWinManager.unregisterActiveWindow(next.windowId);
    final shutdown = rustDeskWinManager.closeAllSubWindows();
    await tester.pump(Duration.zero);
    await shutdown;
    expect(native.where((c) => c.method == 'close'), hasLength(3));
    expect(messages, isEmpty);
  });

  testWidgets('a late activation cannot revive a retiring terminal',
      (tester) async {
    final previous = await rustDeskWinManager.newTerminal('peer_A');
    messenger.setMockMethodCallHandler(_messages, (call) async => true);
    final running = await rustDeskWinManager.newTerminal('peer_A');
    expect(running.windowId, previous.windowId);
    messenger.setMockMethodCallHandler(_messages, (call) async {
      await rustDeskWinManager.unregisterActiveWindow(previous.windowId);
      return true;
    });
    final next = await rustDeskWinManager.newTerminal('peer_A');
    expect(next.windowId, isNot(previous.windowId));
    await tester.pump(Duration.zero);
    expect(binding.stoppedEvents, [subWindowEventChannel(previous.windowId)]);
    expect(native.where((c) => c.method == 'close'), hasLength(1));
    expect(rustDeskWinManager.getActiveWindows(), {next.windowId});
    messenger.setMockMethodCallHandler(_messages, (call) async {
      throw PlatformException(code: '-1', message: 'target window not found.');
    });
    final another = await rustDeskWinManager.newTerminal('peer_B');
    expect(another.windowId, isNot(next.windowId));
    expect(rustDeskWinManager.getActiveWindows(), {another.windowId});
    messenger.setMockMethodCallHandler(_messages, (call) async {
      throw PlatformException(
          code: '-1', message: 'target window channel not found.');
    });
    final fresh = await rustDeskWinManager.newTerminal('peer_C');
    expect(binding.stoppedEvents, [
      subWindowEventChannel(previous.windowId),
      subWindowEventChannel(next.windowId),
    ]);
    expect(rustDeskWinManager.getActiveWindows(),
        {another.windowId, fresh.windowId});
  });

  Future<void> mount(WidgetTester tester, Widget page) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: page,
    ));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 550));
  }

  testWidgets('a native close can be cancelled and cleans up only once',
      (tester) async {
    final tabs = DesktopTabController(tabType: DesktopTabType.terminal);
    tabs.add(TabInfo(key: 'test', label: 'test', page: const SizedBox()));
    final allow = Completer<bool>();
    var calls = 0;
    await mount(
        tester,
        Scaffold(
            body: DesktopTab(
          controller: tabs,
          onWindowCloseButton: () async {
            calls++;
            if (calls == 1) return allow.future;
            tabs.clear();
            return true;
          },
        )));
    final listener =
        tester.state(find.byType(DesktopTab)) as MultiWindowListener;
    listener.onWindowClose();
    listener.onWindowClose();
    await tester.pump();
    expect(calls, 1);
    allow.complete(false);
    await tester.pump();
    expect(tabs.length, 1);
    expect(native.map((c) => c.method), isNot(contains('hide')));
    listener.onWindowClose();
    await tester.pump();
    expect(calls, 2);
    expect(tabs.length, 0);
    expect(messages.where((c) => c.method == kWindowEventHide), hasLength(1));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets(
      'file transfer releases the right session during a same-peer reopen',
      (tester) async {
    desktopType = DesktopType.fileTransfer;
    kWindowType = WindowType.FileTransfer;
    await tester.binding.setSurfaceSize(const Size(1680, 900));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    const params = {'windowId': 42, 'id': 'files'};
    await mount(tester, const FileManagerTabPage(params: params));
    final tabs = Get.find<DesktopTabController>();
    await _deliver(tester, kWindowEventNewFileTransfer, params);
    expect(binding.sessions, hasLength(1));
    binding.closing = Completer<void>();
    tabs.closeBy('files');
    await tester.pump();
    expect(binding.closed, hasLength(1));
    expect(binding.savedPrefs, isEmpty,
        reason: 'no folder was loaded before cancellation');
    expect(native.map((c) => c.method), isNot(contains('close')));
    await _deliver(tester, kWindowEventNewFileTransfer, params);
    await _deliver(tester, kWindowEventNewFileTransfer, params);
    expect(tabs.length, 1);
    expect(binding.sessions, hasLength(1),
        reason: 'the previous transfer still owns the native connection');
    binding.closing!.complete();
    await tester.pump(const Duration(milliseconds: 500));
    await tester.pump();
    expect(binding.sessions, hasLength(2));
    expect(tabs.length, 1);
    expect(native.map((c) => c.method), isNot(contains('close')));
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final result = close();
    await tester.pump();
    expect(await result, isTrue);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, hasLength(2));
    expect(binding.closed.toSet(), hasLength(2));
    expect(tester.takeException(), isNull);
  });

  for (final failure in ['timeout', 'bridge error']) {
    testWidgets('file close $failure only holds its own peer until manual retry',
        (tester) async {
      desktopType = DesktopType.fileTransfer;
      kWindowType = WindowType.FileTransfer;
      await tester.binding.setSurfaceSize(const Size(1680, 900));
      addTearDown(() => tester.binding.setSurfaceSize(null));
      const params = {'windowId': 42, 'id': 'files'};
      await mount(tester, const FileManagerTabPage(params: params));
      final tabs = Get.find<DesktopTabController>();
      binding.closing = Completer<void>();
      tabs.closeBy('files');
      await tester.pump();
      await _deliver(tester, kWindowEventNewFileTransfer, {...params, 'id': 'other'});
      expect(binding.sessions.map((item) => item.$1), ['files', 'other']);
      final old = binding.closed.single;
      await _deliver(tester, kWindowEventNewFileTransfer, params);
      if (failure == 'timeout') {
        await tester.pump(const Duration(seconds: 4));
      } else {
        binding.closing!.completeError(StateError('close failed'));
        await tester.pump();
      }
      await tester.pump();
      expect(find.text('Could not start this session. Close the previous window and try again.'),
          findsOneWidget);
      if (failure == 'timeout') {
        // Closing the error page cannot clear an outstanding native release.
        tabs.closeBy('files');
        await tester.pump();
        await _deliver(tester, kWindowEventNewFileTransfer, params);
        expect(binding.sessions, hasLength(2));
        await tester.pump(const Duration(seconds: 4));
        await tester.pump();
        expect(find.widgetWithText(OutlinedButton, 'Retry'), findsOneWidget);
        binding.closing!.complete();
      }
      binding.closing = null;
      await tester.pump();
      expect(binding.sessions, hasLength(2));
      expect(native.map((c) => c.method), isNot(contains('close')));
      tabs.closeBy('files');
      await tester.pump();
      await _deliver(tester, kWindowEventNewFileTransfer, params);
      expect(binding.sessions.map((item) => item.$1), ['files', 'other', 'files']);
      expect(binding.closed, [old, if (failure == 'bridge error') old]);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
    });
  }

  testWidgets('file window can close while a peer still owns its connection',
      (tester) async {
    desktopType = DesktopType.fileTransfer;
    kWindowType = WindowType.FileTransfer;
    await tester.binding.setSurfaceSize(const Size(1680, 900));
    addTearDown(() => tester.binding.setSurfaceSize(null));
    const original = 'files/r@first.invalid?mode=1';
    const replacement = 'files@first.invalid?mode=2';
    const other = 'files@second.invalid';
    const params = {'windowId': 42, 'id': original};
    await mount(tester, const FileManagerTabPage(params: params));
    final tabs = Get.find<DesktopTabController>();
    binding.closing = Completer<void>();
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final result = close();
    await tester.pump();
    await tester.pump(const Duration(seconds: 4));
    expect(await result, isTrue);
    expect(tabs.pendingWindowClose, isNull);
    final old = binding.closed.single;
    Future<void> open(String id) =>
        _deliver(tester, kWindowEventNewFileTransfer, {...params, 'id': id});
    await open(other);
    await open(replacement);
    await open(original);
    expect(tabs.length, 2);
    expect(tabs.state.value.selectedTabInfo.key, replacement);
    expect(binding.sessions.map((s) => s.$1), [original, other]);
    await tester.pump(const Duration(seconds: 4));
    await tester.pump();
    await tester.tap(find.widgetWithText(OutlinedButton, 'Retry'));
    await tester.pump();
    expect(binding.closed, [old]);
    expect(binding.sessions, hasLength(2));
    binding.closing!.complete();
    await tester.pump();
    await tester.pump();
    expect(binding.sessions.map((s) => s.$1), [original, other, replacement]);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed.toSet(), hasLength(3));
  });

  testWidgets('a previous account can stop its displayed tunnel but cannot add one',
      (tester) async {
    desktopType = DesktopType.portForward;
    kWindowType = WindowType.PortForward;
    binding.rules.add([31001, 'example.invalid', 80]);
    await mount(
        tester,
        const PortForwardTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
          'isRDP': false,
        }));
    expect(find.text('example.invalid'), findsOneWidget);
    binding.currentProfile = false;
    final page = find.byType(PortForwardPage);
    final fields = find.descendant(of: page, matching: find.byType(TextField));
    await tester.enterText(fields.first, '31002');
    await tester.enterText(fields.last, '81');
    await tester.tap(find.text('Add'));
    await tester.pump();
    expect(binding.edits, isEmpty);
    expect(find.text('Account changed. Close this tab and reconnect.'), findsWidgets);
    await tester.pump(const Duration(seconds: 6));
    await tester.tap(find.descendant(of: page, matching: find.byIcon(Icons.close)));
    await tester.pump();
    await tester.pump();
    expect(binding.edits, [31001]);
    expect(find.text('example.invalid'), findsNothing);
    expect(find.text('Could not save the change. The tunnel rule may return next time.'),
        findsOneWidget);
    await tester.pump(const Duration(seconds: 6));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, hasLength(1));
  });

  testWidgets('a CLI read failure invalidates the last observed listener',
      (tester) async {
    desktopType = DesktopType.portForward;
    kWindowType = WindowType.PortForward;
    binding.cliSnapshot = jsonEncode([
      {
        'tunnel_id': 'first',
        'state': 'active',
        'local_port': 31001,
        'remote_host': 'example.invalid',
        'remote_port': 80,
      }
    ]);
    await mount(
        tester,
        const PortForwardTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
          'isRDP': false,
        }));
    expect(find.text('CLI · Active'), findsOneWidget);
    binding.cliSnapshot = '{"error":"directory unavailable"}';
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    expect(find.text('CLI · Active'), findsNothing);
    expect(find.text('CLI · Status unavailable'), findsOneWidget);
    expect(find.text('example.invalid'), findsOneWidget);
    binding.cliSnapshot = '[]';
    await tester.pump(const Duration(seconds: 5));
    await tester.pump();
    expect(find.text('example.invalid'), findsNothing);
    expect(find.text('CLI tunnel status unavailable'), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('same-peer forwarding reselects the tab without switching modes',
      (tester) async {
    desktopType = DesktopType.portForward;
    kWindowType = WindowType.PortForward;
    await mount(
        tester,
        const PortForwardTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
          'isRDP': false,
        }));
    final tabs = Get.find<DesktopTabController>();
    Future<void> open(String id, bool rdp) =>
        _deliver(tester, kWindowEventNewPortForward, {
          'id': id,
          'isRDP': rdp,
          'loginMethod': 'request-approval',
        });
    await open('peer_B', true);
    await open('peer_A', false);
    expect(tabs.state.value.selectedTabInfo.key, 'peer_A');
    await open('peer_B', false);
    expect(tabs.state.value.selectedTabInfo.key, 'peer_B');
    expect(
        find.text(
            'Close the RDP tab for this device before opening TCP tunneling.'),
        findsOneWidget);
    await tester.pump(const Duration(seconds: 6));
    await open('peer_A', true);
    expect(tabs.state.value.selectedTabInfo.key, 'peer_A');
    expect(
        find.text(
            'Close the TCP tunneling tab for this device before opening RDP.'),
        findsOneWidget);
    expect(binding.sessions,
        [('peer_A', false, ''), ('peer_B', true, 'request-approval')]);
    expect(binding.closed, isEmpty);
    await tester.pump(const Duration(seconds: 6));
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    final cancel = close();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 350));
    expect(find.text('Disconnect all devices?'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pump();
    expect(await cancel, isFalse);
    expect(tabs.length, 2);
    binding.confirm = false;
    expect(await close(), isTrue);
    await tester.pump();
    expect(tabs.length, 0);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, hasLength(2));
  });

  for (final terminal in [false, true]) {
    final type = terminal ? 'terminal' : 'forwarding';
    testWidgets('$type keeps tabs opened during close confirmation',
        (tester) async {
      desktopType = terminal ? DesktopType.terminal : DesktopType.portForward;
      kWindowType = terminal ? WindowType.Terminal : WindowType.PortForward;
      binding.persistent = terminal;
      const params = {'windowId': 42, 'id': 'peer_A', 'isRDP': false};
      await mount(
          tester,
          terminal
              ? const TerminalTabPage(params: params)
              : const PortForwardTabPage(params: params));
      if (terminal) {
        TerminalConnectionManager.getExistingConnection('peer_A')!
            .dialogManager
            .dismissAll();
      }
      Future<void> open(int index) => terminal
          ? _deliver(tester, kWindowEventRestoreTerminalSessions, {
              'peer_id': 'peer_A',
              'persistent_sessions': [index],
            })
          : _deliver(tester, kWindowEventNewPortForward,
              {'id': 'peer_$index', 'isRDP': false});
      final tabs = Get.find<DesktopTabController>();
      final close = tester
          .widget<DesktopTab>(find.byType(DesktopTab))
          .onWindowCloseButton!;
      Future<bool> confirm(String button, {bool addTab = false}) async {
        final result = close();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 350));
        expect(find.text('Disconnect all devices?'), findsOneWidget);
        if (addTab) await open(3);
        await tester.tap(find.text(button));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 350));
        return result;
      }

      await open(2);
      expect(tabs.length, 2);
      expect(await confirm('OK', addTab: true), isFalse);
      expect(tabs.length, 3);
      expect(tabs.state.value.selectedTabInfo.key,
          terminal ? 'peer_A_3' : 'peer_3');
      expect(await confirm('Cancel'), isFalse);
      expect(tabs.length, 3);
      expect(binding.closed, isEmpty);
      expect(binding.shellsClosed, isEmpty);
      expect(await confirm('OK'), isTrue);
      expect(tabs.length, 0);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 1));
      expect(binding.closed, hasLength(terminal ? 1 : 3));
    });
  }

  testWidgets('a reopened tab survives an overlapping native close',
      (tester) async {
    final tabs = DesktopTabController(tabType: DesktopTabType.fileTransfer);
    final pending = Completer<void>();
    tabs.pendingWindowClose = pending.future;
    await mount(tester, Scaffold(body: DesktopTab(controller: tabs)));
    final listener =
        tester.state(find.byType(DesktopTab)) as MultiWindowListener;
    listener.onWindowClose();
    await tester.pump();
    expect(native.map((c) => c.method), isNot(contains('hide')));
    tabs.add(TabInfo(key: 'next', label: 'next', page: const SizedBox()));
    pending.complete();
    await tester.pump();
    expect(tabs.length, 1);
    expect(native.map((c) => c.method), isNot(contains('hide')));
    expect(messages, isEmpty);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('last manual close waits for the shared connection once',
      (tester) async {
    desktopType = DesktopType.terminal;
    kWindowType = WindowType.Terminal;
    binding.persistent = true;
    binding.closing = Completer<void>();
    await mount(
        tester,
        const TerminalTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
          'terminalId': 5,
        }));
    final tabs = Get.find<DesktopTabController>();
    final ffi = TerminalConnectionManager.getExistingConnection('peer_A')!;
    ffi.dialogManager.dismissAll();
    const restore = {
      'peer_id': 'peer_A',
      'persistent_sessions': [5, 6, 7]
    };
    await _deliver(tester, kWindowEventRestoreTerminalSessions, restore);
    ffi.terminalModels[6]!.handleTerminalResponse({
      'type': 'opened',
      'success': true,
      'terminal_id': 6,
    });
    await tester.pump();
    tabs.state.value.selectedTabInfo.onTabCloseButton!();
    await tester.pump();
    expect(binding.shellsClosed, [6]);
    await _deliver(tester, kWindowEventRestoreTerminalSessions, restore);
    await tester.pump(const Duration(milliseconds: 300));
    await tester.pump(const Duration(milliseconds: 300));
    expect(tabs.state.value.tabs.map((t) => t.key), ['peer_A_5', 'peer_A_7']);
    tabs.state.value.selectedTabInfo.onTabCloseButton!();
    await tester.pump();
    expect(binding.closed, isEmpty);
    ffi.terminalModels[5]!.handleTerminalResponse({
      'type': 'opened',
      'success': true,
      'terminal_id': 5,
    });
    await tester.pump();
    tabs.state.value.selectedTabInfo.onTabCloseButton!();
    await tester.pump();
    expect(tabs.length, 0);
    final listener =
        tester.state(find.byType(DesktopTab)) as MultiWindowListener;
    listener.onWindowClose();
    await tester.pump();
    expect(native.map((c) => c.method), isNot(contains('hide')));
    expect(native.map((c) => c.method), isNot(contains('close')));
    expect(binding.closed, [ffi.sessionId]);
    expect(binding.shellsClosed, [6]);
    binding.closing!.complete();
    await tester.pump();
    expect(messages.where((c) => c.method == kWindowEventHide), hasLength(1));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('native close joins a non-persistent shell already closing',
      (tester) async {
    desktopType = DesktopType.terminal;
    kWindowType = WindowType.Terminal;
    binding.closingShell = Completer<void>();
    await mount(
        tester,
        const TerminalTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
        }));
    final tabs = Get.find<DesktopTabController>();
    final ffi = TerminalConnectionManager.getExistingConnection('peer_A')!;
    ffi.dialogManager.dismissAll();
    ffi.terminalModels[1]!.handleTerminalResponse({
      'type': 'opened',
      'success': true,
      'terminal_id': 1,
    });
    await tester.pump();
    tabs.state.value.selectedTabInfo.onTabCloseButton!();
    final listener =
        tester.state(find.byType(DesktopTab)) as MultiWindowListener;
    listener.onWindowClose();
    await tester.pump();
    expect(native.map((c) => c.method), isNot(contains('hide')));
    expect(binding.shellsClosed, [1]);
    expect(binding.closed, isEmpty);
    binding.closingShell!.complete();
    await tester.pump();
    expect(binding.closed, [ffi.sessionId]);
    expect(messages.where((c) => c.method == kWindowEventHide), hasLength(1));
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets(
      'closing during restore stops new shells and waits for native release',
      (tester) async {
    desktopType = DesktopType.terminal;
    kWindowType = WindowType.Terminal;
    binding.confirm = false;
    binding.persistent = true;
    binding.closing = Completer<void>();
    await mount(
        tester,
        const TerminalTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
          'loginMethod': 'request-approval',
        }));
    final tabs = Get.find<DesktopTabController>();
    final ffi = TerminalConnectionManager.getExistingConnection('peer_A')!;
    ffi.dialogManager.dismissAll();
    const restore = {
      'peer_id': 'peer_A',
      'persistent_sessions': [1, 2, 2, 3, 4]
    };
    await _deliver(tester, kWindowEventRestoreTerminalSessions, restore);
    await _deliver(tester, kWindowEventRestoreTerminalSessions, restore);
    expect(tabs.state.value.tabs.map((t) => t.key), ['peer_A_1', 'peer_A_2']);
    for (final entry in ffi.terminalModels.entries) {
      entry.value.handleTerminalResponse({
        'type': 'opened',
        'success': true,
        'terminal_id': entry.key,
      });
    }
    await tester.pump();
    final close =
        tester.widget<DesktopTab>(find.byType(DesktopTab)).onWindowCloseButton!;
    var finished = false;
    final done = close().then((value) => finished = value);
    await tester.pump(const Duration(milliseconds: 500));
    expect(tabs.length, 0);
    expect(finished, isFalse);
    expect(binding.sessions, [('peer_A', false, 'request-approval')]);
    expect(binding.closed, [ffi.sessionId]);
    expect(binding.shellsClosed, isEmpty);
    expect(TerminalConnectionManager.getConnectionCount(), 0);
    binding.closing!.complete();
    await tester.pump();
    expect(await done, isTrue);
    await _deliver(tester, kWindowEventRestoreTerminalSessions, restore);
    expect(tabs.length, 0);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(tester.takeException(), isNull);
  });

  testWidgets('manual disconnect cannot wait forever on a stalled release',
      (tester) async {
    desktopType = DesktopType.terminal;
    kWindowType = WindowType.Terminal;
    binding.closing = Completer<void>();
    await mount(
        tester,
        const TerminalTabPage(params: {
          'windowId': 42,
          'id': 'peer_A',
        }));
    final ffi = TerminalConnectionManager.getExistingConnection('peer_A')!;
    ffi.dialogManager.dismissAll();
    closeConnection(id: 'peer_A');
    closeConnection(id: 'peer_A');
    await tester.pump();
    expect(binding.closed, [ffi.sessionId]);
    expect(native.map((c) => c.method), isNot(contains('close')));
    await tester.pump(const Duration(seconds: 3));
    expect(native.where((c) => c.method == 'close'), hasLength(1));
    expect(TerminalConnectionManager.getConnectionCount(), 0);
    binding.closing!.complete();
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
    expect(binding.closed, hasLength(1));
    expect(tester.takeException(), isNull);
  });
}
