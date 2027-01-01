import 'dart:convert';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show HardwareKeyboard, LogicalKeyboardKey;
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/geodom_update_dialog.dart';
import 'package:flutter_hbb/common/widgets/overlay.dart' show QualityMonitor;
import 'package:flutter_hbb/common/widgets/peer_card.dart';
import 'package:flutter_hbb/common/widgets/peer_tab_page.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/mobile/pages/connection_page.dart';
import 'package:flutter_hbb/mobile/remote_session.dart' show MobileSessionBar;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/mobile/pages/server_page.dart'
    show PermissionChecker;
import 'package:flutter_hbb/models/model.dart' show FFI, QualityMonitorModel;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart' show Client;
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'fixtures/client_binding.dart';
import 'fixtures/ui_preview.dart';

class _VisibleMonitor extends QualityMonitorModel {
  _VisibleMonitor() : super(WeakReference(gFFI));

  @override
  bool get show => true;
}

class _SharingSession extends FFI {
  _SharingSession() : super.global();
  final calls = <String>[];

  @override
  Future<bool> invokeMethod(String method, [dynamic arguments]) async {
    calls.add(method);
    return true;
  }
}

class _AndroidBinding extends ClientBinding {
  int stops = 0;

  @override
  bool mainIsInstalled({dynamic hint}) => false;

  @override
  Future<void> mainStopService({dynamic hint}) async {
    stops++;
  }

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == 'show-scam-warning' ? 'N' : super.mainGetLocalOption(key: key);

  final sortWrites = <String>[];

  @override
  Future<void> setLocalFlutterOption(
      {required String k, required String v, dynamic hint}) async {
    if (k == kOptionPeerSorting) sortWrites.add(v);
    await super.setLocalFlutterOption(k: k, v: v, hint: hint);
  }
}

void main() {
  final binding = _AndroidBinding()..visibleTabs = '[true,true,true,true,true]';
  final android = TargetPlatformVariant.only(TargetPlatform.android);

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() {
    final mobile = isMobile;
    final portrait = stateGlobal.isPortrait.value;
    final visibility = VisibilityDetectorController.instance;
    final interval = visibility.updateInterval;
    visibility.updateInterval = Duration.zero;
    isMobile = true;
    stateGlobal.isPortrait.value = true;
    addTearDown(() {
      gFFI.dialogManager.dismissAll();
      stateGlobal.updateUrl.value = '';
      stateGlobal.isPortrait.value = portrait;
      isMobile = mobile;
      visibility.updateInterval = interval;
    });
  });

  Future<void> showPermissions(
      WidgetTester tester, _SharingSession session, int sdk) async {
    final previous = androidVersion;
    androidVersion = sdk;
    addTearDown(() => androidVersion = previous);
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: Scaffold(
          body: SingleChildScrollView(
        child: ChangeNotifierProvider.value(
          value: session.serverModel,
          child: PermissionChecker(key: ValueKey(sdk)),
        ),
      )),
    ));
    await tester.pumpAndSettle();
  }

  testWidgets(
      'screen capture can be requested again without stopping file transfers',
      (tester) async {
    final session = _SharingSession();
    final model = session.serverModel;
    addTearDown(binding.disconnected.clear);
    final file =
        Client(42, true, true, false, 'files', 'fixture', false, false, false);
    model.clients.add(file);
    model.updateAndroidState('media', true);
    model.updateAndroidState('media', false);
    await showPermissions(tester, session, 30);
    await tester.tap(find.text('Screen Capture'));
    await tester.pumpAndSettle();
    expect(session.calls, ['request_screen_capture']);
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(find.text('Stop service'), findsOneWidget);
    expect(model.clients.single, same(file));
    expect(binding.disconnected, isEmpty);
    expect(model.isStart, isTrue);
    expect(model.mediaOk, isFalse);
    model.updateAndroidState('media', true);
    await tester.pump();
    expect(
        tester
            .widget<SwitchListTile>(
                find.widgetWithText(SwitchListTile, 'Screen Capture'))
            .value,
        isTrue);
    await tester.tap(find.text('Stop service'));
    await tester.pumpAndSettle();
    expect(find.text('android_stop_service_tip'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(session.calls, ['request_screen_capture']);
    expect(model.clients.single, same(file));
    await tester.tap(find.text('Stop service'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(session.calls, ['request_screen_capture', 'stop_service']);
    expect(binding.disconnected, [file.id]);
    expect(model.isStart, isFalse);
    expect(find.text('Stop service'), findsNothing);
  }, variant: android);

  testWidgets(
      'screen capture reattaches to a running host but ignores stale state while stopping',
      (tester) async {
    final session = _SharingSession();
    final model = session.serverModel;
    model.updateAndroidState('media', false, running: true);
    await showPermissions(tester, session, 30);
    expect(find.text('Stop service'), findsOneWidget);
    expect(session.calls, isEmpty);
    await tester.tap(find.text('Screen Capture'));
    await tester.pumpAndSettle();
    expect(session.calls, ['request_screen_capture']);
    final previousStops = binding.stops;
    final stop = model.stopService();
    model.updateAndroidState('media', true, running: true);
    expect(model.isStart, isFalse);
    expect(model.mediaOk, isFalse);
    await stop;
    expect(binding.stops, previousStops + 1);
    await tester.pumpAndSettle();
    expect(find.text('Stop service'), findsNothing);
    expect(session.calls, ['request_screen_capture', 'stop_service']);
  }, variant: android);

  testWidgets('screen capture shows the Android audio requirement on API 29',
      (tester) async {
    final session = _SharingSession();
    await showPermissions(tester, session, 29);
    final audioSwitch = find.ancestor(
        of: find.textContaining('Audio Capture'),
        matching: find.byType(SwitchListTile));
    expect(find.textContaining('Android 11+'), findsOneWidget);
    expect(tester.widget<SwitchListTile>(audioSwitch).onChanged, isNull);
    await showPermissions(tester, session, 30);
    expect(find.textContaining('Android 11+'), findsNothing);
    expect(find.text('Audio Capture'), findsOneWidget);
    expect(tester.widget<SwitchListTile>(audioSwitch).onChanged, isNotNull);
  }, variant: android);

  testWidgets('Android device search and view controls stay touch sized',
      (tester) async {
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await preparePreviews(tester, binding);
    binding.lastId.complete('');
    final tabs = gFFI.peerTabModel;
    final enabled = tabs.isEnabled;
    tabs.isEnabled = List.filled(enabled.length, true);
    addTearDown(() => tabs.isEnabled = enabled);
    stateGlobal.updateUrl.value = 'https://example.invalid/update';
    final page = MultiProvider(
      providers: [
        ChangeNotifierProvider.value(value: gFFI.ffiModel),
        ChangeNotifierProvider.value(value: gFFI.peerTabModel),
      ],
      child: ConnectionPage(appBarActions: const []),
    );
    await renderFixture(tester, page, const Size(320, 640), MyTheme.lightTheme,
        scale: 1.3);
    await platformFFI.tryHandle({
      'name': LoadEvent.recent,
      'peers': jsonEncode([
        {'id': '100000001', 'platform': 'Windows', 'alias': 'Design Lab'},
        {'id': '100000002', 'platform': 'Linux', 'alias': 'Studio'},
      ]),
    });
    await tester.pumpAndSettle();
    final update =
        find.widgetWithText(ListTile, translate('Download new version'));
    expect(tester.getSize(update).height, greaterThanOrEqualTo(48));
    final field = find.descendant(
        of: find.byType(PeerSearchBar), matching: find.byType(TextField));
    expect(tester.getSize(field).height, 48);
    expect(tester.getSize(field).width, greaterThanOrEqualTo(160));
    final card = find.byType(RecentPeerCard).first;
    final tap = find.descendant(of: card, matching: find.byType(GestureDetector));
    final singleTap = tester.widgetList<GestureDetector>(tap).firstWhere(
        (gesture) => gesture.onLongPress != null && gesture.onTap != null);
    expect(singleTap.onDoubleTap, isNull,
        reason: 'A phone tap must not wait for a second tap');
    await captureFixture(tester, 'android-devices');
    await tester.tap(field);
    await tester.pumpAndSettle();
    await tester.enterText(field, 'Missing device');
    await tester.pumpAndSettle();
    expect(find.byType(RecentPeerCard), findsNothing);
    final focus = tester.widget<TextField>(field).focusNode!;
    expect(focus.hasFocus, isTrue);
    await tester.binding.setSurfaceSize(const Size(320, 230));
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(field).focusNode, same(focus));
    expect(focus.hasFocus, isTrue);
    await tester.binding.setSurfaceSize(const Size(320, 640));
    await tester.pumpAndSettle();
    await tester.enterText(field, 'Lab');
    await tester.pumpAndSettle();
    expect(find.byType(RecentPeerCard), findsOneWidget);
    await tester.tap(find.descendant(
        of: find.byType(PeerSearchBar), matching: find.byIcon(Icons.close)));
    await tester.pumpAndSettle();
    expect(find.byType(RecentPeerCard), findsNWidgets(2));

    stateGlobal.isPortrait.value = false;
    stateGlobal.updateUrl.value = '';
    await renderFixture(tester, page, const Size(720, 360), MyTheme.darkTheme);
    await tester.pumpAndSettle();
    expect(tester.getSize(find.byTooltip(translate('Search'))),
        const Size.square(48));
    await tester.tap(find.byTooltip(translate('Change view')));
    await tester.pumpAndSettle();
    final list = find.widgetWithText(
        CheckedPopupMenuItem<PeerUiType>, translate('List'));
    await tester.tap(list.hitTestable());
    await tester.pumpAndSettle();
    expect(find.byIcon(Icons.view_list_rounded), findsOneWidget);
    final more = find.widgetWithIcon(IconButton, Icons.more_vert);
    expect(tester.getSize(more.first), const Size.square(48));
    await captureFixture(tester, 'android-devices-landscape-dark');

    final previousSort = peerSort.value;
    addTearDown(() => peerSort.value = previousSort);
    final sort = find.byTooltip(translate('Sort by'));
    expect(sort, findsNothing);
    await tester.tap(find.byTooltip(translate('Favorites')));
    await tester.pumpAndSettle();
    await tester.tap(sort);
    await tester.pumpAndSettle();
    final byId = find.widgetWithText(
        CheckedPopupMenuItem<String>, translate(PeerSortType.remoteId));
    expect(tester.widget<CheckedPopupMenuItem<String>>(byId).checked, isTrue);
    expect(binding.sortWrites, isEmpty);
    final host = find.widgetWithText(
        CheckedPopupMenuItem<String>, translate(PeerSortType.remoteHost));
    await tester.tap(host.hitTestable());
    await tester.pumpAndSettle();
    await tester.tap(sort);
    await tester.pumpAndSettle();
    expect(tester.widget<CheckedPopupMenuItem<String>>(host).checked, isTrue);
    await tester.tap(host.hitTestable());
    await tester.pumpAndSettle();
    expect(binding.sortWrites, [PeerSortType.remoteHost]);
    await tester.tap(find.byTooltip(translate('Recent sessions')));
    await tester.pumpAndSettle();
    expect(sort, findsNothing);
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump(const Duration(seconds: 1));
    expect(tester.takeException(), isNull);
  }, variant: android);

  testWidgets('session stats keep the same canvas during a modified drag',
      (tester) async {
    addTearDown(() => tester.binding.setSurfaceSize(null));
    final monitor = _VisibleMonitor();
    monitor.setConnectionDiagnostics({
      'round': '1',
      'direct': 'true',
      'transport': 'UDP',
      'egress': 'Ethernet',
    });
    monitor.updateQualityStatus({'delay': '35', 'codec_format': 'AV1'});
    var exits = 0;
    final events = <String>[];
    final page = Stack(children: [
      Positioned.fill(
        child: MouseRegion(
          onExit: (_) => exits++,
          child: Listener(
            behavior: HitTestBehavior.opaque,
            onPointerDown: (_) => events.add('down'),
            onPointerUp: (_) => events.add('up'),
            onPointerMove: (_) {
              if (HardwareKeyboard.instance.isShiftPressed) events.add('move');
            },
          ),
        ),
      ),
      QualityMonitor(monitor),
    ]);
    await renderFixture(tester, page, const Size(800, 480), MyTheme.darkTheme);
    expect(find.text('AV1'), findsOneWidget);
    final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
    const start = Offset(20, 40);
    final panel = tester.getCenter(find.text('35 ms'));
    await mouse.addPointer(location: start);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await mouse.down(start);
    await mouse.moveTo(panel);
    await mouse.up();
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    expect(events, ['down', 'move', 'up']);
    expect(exits, 0);
    await mouse.removePointer();
    events.clear();
    await renderFixture(tester, page, const Size(390, 172), MyTheme.darkTheme,
        scale: 1.3);
    expect(find.text('AV1'), findsNothing);
    await tester.tapAt(tester.getCenter(find.text('35 ms')));
    expect(events, ['down', 'up']);
    expect(tester.takeException(), isNull);
  }, variant: android);

  testWidgets('narrow desktop and camera toolbars keep disconnect and collapse visible',
      (tester) async {
    await preparePreviews(tester, binding);
    addTearDown(() => tester.binding.setSurfaceSize(null));
    final tapped = <int>[];
    final toolbar = MobileSessionBar(
      onDisconnect: () => tapped.add(0),
      actions: [
        for (final item in [
          (1, Icons.tv),
          (2, Icons.keyboard),
          (3, Icons.touch_app),
          (4, Icons.message),
          (5, Icons.more_vert),
        ])
          IconButton(
            onPressed: () => tapped.add(item.$1),
            icon: Icon(item.$2),
            color: Colors.white,
          ),
      ],
      collapse: IconButton(
          onPressed: () => tapped.add(6),
          icon: const Icon(Icons.expand_more),
          color: Colors.white),
    );
    await renderFixture(tester, toolbar, const Size(320, 90), MyTheme.darkTheme,
        scale: 1.35);
    final close = find.byIcon(Icons.clear);
    final pinned = tester.getCenter(close);
    expect(tester.getSize(find.byType(IconButton).first).width, greaterThanOrEqualTo(48));
    await captureFixture(tester, 'android-session-bar');
    await tester.drag(find.byType(SingleChildScrollView), const Offset(-100, 0));
    await tester.pumpAndSettle();
    expect(tester.getCenter(close), pinned);
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.tap(find.byIcon(Icons.expand_more));
    await tester.tap(close);
    expect(tapped, [5, 6, 0]);

    final camera = MobileSessionBar(
      onDisconnect: toolbar.onDisconnect,
      actions: [toolbar.actions[0], ...toolbar.actions.skip(3)],
      collapse: toolbar.collapse,
    );
    await renderFixture(tester, camera, const Size(200, 90), MyTheme.lightTheme);
    await tester.drag(find.byType(SingleChildScrollView), const Offset(-80, 0));
    await tester.pumpAndSettle();
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.tap(find.byIcon(Icons.expand_more));
    await tester.tap(close);
    expect(tapped.skip(3), [5, 6, 0]);
    expect(tester.takeException(), isNull);
  }, variant: android);

  testWidgets('Android update actions stay reachable with a long changelog',
      (tester) async {
    addTearDown(() => tester.binding.setSurfaceSize(null));
    await preparePreviews(tester, binding);
    final overlay = OverlayKeyState();
    gFFI.dialogManager.setOverlayState(overlay);
    await renderFixture(tester, Overlay(key: overlay.key),
        const Size(360, 600), MyTheme.darkTheme, scale: 1.3);
    final info = GeodomUpdateInfo(
      url: 'https://example.invalid/update',
      releaseId: '1.5.5-r12345',
      version: '1.5.5',
      changelog: [
        '- 设备列表支持按名称和设备 ID 搜索。',
        '- 窄屏时，常用操作会自动分行显示。',
        '- 支持在深色模式下查看更新说明。',
        '- 调整画质菜单中的文字清晰选项。',
        '- 改善横屏时设备列表的显示效果。',
        '- 调整大字体下的按钮与标题间距。',
      ].join('\n'),
      publishedAt: '2026-01-01',
    );
    for (final manual in [false, true]) {
      final shown = showGeodomUpdateDialog(info, isManual: manual);
      await tester.pumpAndSettle();
      expect(find.text(translate('New version available')), findsOneWidget);
      expect(find.text(translate('Skip this version')),
          manual ? findsNothing : findsOneWidget);
      expect(find.text(translate('Download')).hitTestable(), findsOneWidget);
      expect(find.byIcon(Icons.circle), findsNWidgets(6));
      if (!manual) await captureFixture(tester, 'android-update-dark');
      await tester.tap(find.text(translate('Later')));
      await tester.pumpAndSettle();
      expect(await shown, isTrue);
      expect(find.byType(CustomAlertDialog), findsNothing);
    }
  }, variant: android);
}
