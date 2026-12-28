import 'dart:async';
import 'dart:convert';

import 'package:bot_toast/bot_toast.dart';
import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/remote_page.dart';
import 'package:flutter_hbb/desktop/pages/remote_tab_page.dart';
import 'package:flutter_hbb/desktop/pages/view_camera_page.dart';
import 'package:flutter_hbb/desktop/pages/view_camera_tab_page.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/main.dart' show kWindowId;
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final selected = <SessionID>[];
  final restarts = <SessionID>[];

  @override
  bool isOutgoingOnly({dynamic hint}) => false;
  @override
  bool isCustomClient({dynamic hint}) => false;
  @override
  String mainGetAppNameSync({dynamic hint}) => 'Test';
  @override
  String mainGetEnv({required String key, dynamic hint}) =>
      key == 'DISABLE_RUSTDESK_RESTORE_WINDOW_POSITION' ? '1' : '';
  @override
  String mainGetPeerOptionSync(
          {required String id, required String key, dynamic hint}) =>
      '';
  @override
  String mainGetPeerSync({required String id, dynamic hint}) =>
      '{"info":{"hostname":""}}';
  @override
  void setCurSessionId({required SessionID sessionId, dynamic hint}) =>
      selected.add(sessionId);
  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {}
  @override
  Future<void> sessionRestartRemoteDevice(
      {required SessionID sessionId, dynamic hint}) async {
    restarts.add(sessionId);
  }
}

// Only the tab bar and its menus are rendered. No viewer starts a connection.
class _Remote extends RemotePage {
  @override
  final FFI mountedFfi;
  _Remote(this.mountedFfi)
      : super(id: mountedFfi.id, toolbarState: ToolbarState());
  @override
  State<RemotePage> createState() => _BlankViewer();
}

class _BlankViewer extends State<RemotePage> {
  @override
  Widget build(BuildContext context) => const SizedBox.shrink();
}

class _Camera extends ViewCameraPage {
  @override
  final FFI mountedFfi;
  _Camera(this.mountedFfi)
      : super(id: mountedFfi.id, toolbarState: ToolbarState());
}

TabInfo _tab(FFI ffi, {bool camera = false}) => TabInfo(
    key: ffi.id, label: ffi.id, page: camera ? _Camera(ffi) : _Remote(ffi));

class _Window extends ConnectionTabPage {
  final List<FFI> viewers;
  _Window(this.viewers)
      : super(params: {'id': viewers.first.id, 'windowId': 1});

  @override
  State<ConnectionTabPage> createState() {
    final state = super.createState();
    final tabs = Get.find<DesktopTabController>().state.value.tabs;
    tabs.clear();
    for (final ffi in viewers) {
      ConnectionTypeState.init(ffi.id);
      ConnectionTypeState.find(ffi.id)
        ..setSecure(true)
        ..setDirect(true)
        ..setStreamType('TCP');
      tabs.add(_tab(ffi));
    }
    return state;
  }
}

const _events = MethodChannel('mixin.one/flutter_multi_window_channel');
const _windows = MethodChannel('mixin.one/flutter_multi_window');

DesktopTabController _receiver(bool camera, {int? display}) {
  final params = {'windowId': 1, 'id': 'A', 'display': display};
  final page = camera
      ? ViewCameraTabPage(params: params)
      : ConnectionTabPage(params: params);
  // Install the real window receiver before its PageView gets a frame.
  page.createElement();
  return Get.find<DesktopTabController>();
}

Future<dynamic> _receive(
    WidgetTester tester, String method, Object args) async {
  final call = MethodCall(method, {
    'fromWindowId': 0,
    'arguments': args is String ? args : jsonEncode(args),
  });
  ByteData? response;
  await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
      _events.name,
      _events.codec.encodeMethodCall(call),
      (data) => response = data);
  return _events.codec.decodeEnvelope(response!);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final binding = _Binding();
  final windows = <MethodCall>[];
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() {
    kWindowId = 1;
    windows.clear();
    binding.selected.clear();
    binding.restarts.clear();
    messenger.setMockMethodCallHandler(_windows, (call) async {
      windows.add(call);
      return call.method == 'isMaximized' ? false : null;
    });
    messenger.setMockMethodCallHandler(_events, (_) async => null);
  });
  tearDown(() {
    kWindowId = null;
    DesktopMultiWindow.setMethodHandler(null);
    messenger.setMockMethodCallHandler(_windows, null);
    messenger.setMockMethodCallHandler(_events, null);
    stateGlobal.relativeMouseModeState.clear();
    Get.reset();
  });

  for (final camera in [false, true]) {
    final event =
        camera ? kWindowEventNewViewCamera : kWindowEventNewRemoteDesktop;
    final type = camera ? 'camera' : 'remote';
    testWidgets('$type destroy releases peer state before the first frame',
        (tester) async {
      final controller = _receiver(camera);
      await _receive(tester, event, {'id': 'B'});
      expect(RemoteCountState.find().value, 2);
      for (final id in ['A', 'B']) {
        ConnectionTypeState.find(id)
          ..setSecure(true)
          ..setDirect(true)
          ..setStreamType('TCP');
        stateGlobal.relativeMouseModeState[id] = true;
      }
      await _receive(tester, 'onDestroy', '');
      expect(controller.length, 0);
      expect(RemoteCountState.find().value, 0);
      for (final id in ['A', 'B']) {
        expect(
            Get.isRegistered<ConnectionType>(tag: ConnectionTypeState.tag(id)),
            isFalse);
        expect(
            Get.isRegistered<RxInt>(tag: CurrentDisplayState.tag(id)), isFalse);
        expect(stateGlobal.relativeMouseModeState.containsKey(id), isFalse);
      }
      await _receive(tester, event, {'id': 'A'});
      expect(ConnectionTypeState.find('A').isValid(), isFalse);
      expect(RemoteCountState.find().value, 1);
      await tester.pump(const Duration(milliseconds: 250));
      expect(windows.any((c) => c.method == 'close'), isFalse);
    });

    testWidgets('$type reopens a peer without resetting its selected monitor',
        (tester) async {
      final controller = _receiver(camera, display: 2);
      final first = controller.widget('A')! as StatefulWidget;
      // Even an allocated element does not have an FFI until initState.
      first.createElement();
      CurrentDisplayState.find('A').value = 2;
      await _receive(tester, event, {'id': 'A'});
      expect(controller.widget('A'), same(first));
      expect(CurrentDisplayState.find('A').value, 2);
      expect(binding.selected, isEmpty);
      expect(await _receive(tester, kWindowEventActiveSession, 'A'), isTrue);
      expect(await _receive(tester, kWindowEventGetSessionIdList, ''), '');
      for (final index in [0, 2]) {
        expect(
            await _receive(tester, kWindowEventActiveDisplaySession,
                {'id': 'A', 'display': index}),
            index == 2);
      }

      final a = FFI(null)..id = 'A';
      a.ffiModel.pi
        ..currentDisplay = 1
        ..isSet.value = true;
      final tabs = controller.state.value;
      tabs.tabs[0] = _tab(a, camera: camera);
      tabs.tabs.add(_tab(FFI(null)..id = 'B', camera: camera));
      tabs.selected = 1;
      CurrentDisplayState.find('A').value = 1;
      BlockInputState.find('A').value = true;
      FingerprintState.find('A').value = 'present';
      final mounted = controller.widget('A');
      await _receive(tester, event, {'id': 'A'});
      expect(controller.length, 2);
      expect(tabs.selectedTabInfo.page, same(mounted));
      expect(binding.selected, [a.sessionId]);
      expect(CurrentDisplayState.find('A').value, 1);
      expect(BlockInputState.find('A').value, isTrue);
      expect(FingerprintState.find('A').value, 'present');
      expect(
          windows
              .where((c) => c.method == 'setTitle')
              .single
              .arguments['title'],
          startsWith('A - '));
      expect(windows.any((c) => c.method == 'setFullscreen'), isFalse);
      expect(
          await _receive(tester, kWindowEventActiveDisplaySession,
              {'id': 'A', 'display': 2}),
          isFalse);
      expect(
          await _receive(tester, kWindowEventActiveDisplaySession,
              {'id': 'A', 'display': 1}),
          isTrue);
      await tester.pump(const Duration(milliseconds: 150));
    });

    testWidgets('$type preserves a replacement during the last tab close',
        (tester) async {
      final controller = _receiver(camera);
      final previous = controller.widget('A');
      final hidden = Completer<bool>();
      messenger.setMockMethodCallHandler(_windows, (call) async {
        windows.add(call);
        if (call.method == 'isHidden') return hidden.future;
        return null;
      });
      controller.closeBy('A');
      expect(windows.single.method, 'isHidden');
      await _receive(tester, event, {'id': 'A'});
      final replacement = controller.widget('A');
      expect(replacement, isNot(same(previous)));
      CurrentDisplayState.find('A').value = kAllDisplayValue;
      await _receive(tester, event, {'id': 'A'});
      hidden.complete(false);
      await tester.pump(const Duration(milliseconds: 250));
      expect(windows.any((c) => c.method == 'close'), isFalse);
      expect(controller.widget('A'), same(replacement));
      expect(CurrentDisplayState.find('A').value, kAllDisplayValue);
      expect(binding.selected, isEmpty);
    });

    testWidgets(
        '$type accepts new displays and tab transfers into a reused window',
        (tester) async {
      final controller = _receiver(camera);
      final previous = controller.widget('A');
      final moved = FFI(null).sessionId;
      for (final transfer in [false, true]) {
        controller.clear();
        await _receive(tester, event, {
          'id': 'A',
          'tab_window_id': 7,
          if (transfer) 'session_id': moved.toString(),
          if (!transfer) ...{
            'display': 1,
            'displays': [1]
          },
        });
        final dynamic next = controller.widget('A');
        expect(next, isNot(same(previous)));
        expect(next.tabWindowId, 7);
        expect(next.sessionId, transfer ? moved : null);
        expect(next.display, transfer ? null : 1);
        expect(next.mountedFfi, isNull);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 150));
      }
      expect(binding.selected, isEmpty);
    });
  }

  testWidgets('a pending close does not include a replacement with the same ID',
      (tester) async {
    final controller = _receiver(false);
    await _receive(tester, kWindowEventNewRemoteDesktop, {'id': 'B'});
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const Scaffold(),
    ));
    final context = tester.element(find.byType(Scaffold));
    bool? result;
    controller.closeRemoteTabs(context).then((value) => result = value);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    expect(find.text('Disconnect all devices?'), findsOneWidget);
    final previous = controller.widget('A');
    controller.closeBy('A');
    await _receive(tester, kWindowEventNewRemoteDesktop, {'id': 'A'});
    expect(controller.widget('A'), isNot(same(previous)));
    final replacement = ConnectionTypeState.find('A');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(result, isFalse);
    expect(controller.length, 2);
    expect(ConnectionTypeState.find('A'), same(replacement));
    result = null;
    controller.closeRemoteTabs(context).then((value) => result = value);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 350));
    await tester.pumpAndSettle();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(result, isTrue);
    expect(controller.length, 0);
    expect(RemoteCountState.find().value, 0);
    expect(Get.isRegistered<ConnectionType>(tag: ConnectionTypeState.tag('A')),
        isFalse);
  });

  testWidgets(
      'restart dialog names the clicked peer even after first tab closes',
      (tester) async {
    final a = FFI(null)..id = 'Alpha';
    final b = FFI(null)..id = 'Bravo';
    for (final ffi in [a, b]) {
      ffi.ffiModel.pi
        ..hostname = 'same-host'
        ..username = 'operator'
        ..platform = kPeerPlatformLinux
        ..isSet.value = true;
    }
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      builder: BotToastInit(),
      navigatorObservers: [BotToastNavigatorObserver()],
      theme: MyTheme.lightTheme,
      home: _Window([a, b]),
    ));
    await tester.pump(const Duration(milliseconds: 550));

    Future<void> openDialog() async {
      await tester.tap(find.text('Bravo'),
          kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
      await tester.pump();
      await tester.pumpAndSettle();
      await tester.tap(find.text('Restart remote device'));
      await tester.pumpAndSettle();
      expect(Get.find<DesktopTabController>().state.value.selectedTabInfo.key,
          'Bravo');
      expect(find.text('Copy Fingerprint'), findsNothing);
      expect(find.textContaining('operator@same-host(Bravo)'), findsOneWidget);
      expect(find.textContaining('operator@same-host(Alpha)'), findsNothing);
    }

    await openDialog();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(find.textContaining('operator@same-host(Bravo)'), findsNothing);
    expect(binding.restarts, isEmpty);
    Get.find<DesktopTabController>().closeBy('Alpha');
    await tester.pumpAndSettle();
    await openDialog();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(binding.restarts, [b.sessionId]);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump(const Duration(milliseconds: 600));
  });
}
