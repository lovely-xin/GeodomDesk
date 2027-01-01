import 'dart:async';

import 'package:flutter/material.dart' show MaterialApp;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';
import 'package:vector_math/vector_math.dart' show Vector2;

import 'fixtures/client_binding.dart';

class _ViewerBinding extends ClientBinding {
  final sizes = <int, (int, int)>{};
  final remoteReads = <String>[];
  final created = <String>[];
  bool viewOnly = false;
  String? viewStyle;
  String? scrollStyle;

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      key == 'transfer-job-id' ? '1' : super.mainGetCommonSync(key: key);

  @override
  Future<void> sessionReadRemoteDir(
      {required SessionID sessionId,
      required String path,
      required bool includeHidden,
      dynamic hint}) async {
    remoteReads.add(path);
  }

  @override
  Future<void> sessionCreateDir(
      {required SessionID sessionId,
      required int actId,
      required String path,
      required bool isRemote,
      dynamic hint}) async {
    if (isRemote) created.add(path);
  }

  @override
  int versionToNumber({required String v, dynamic hint}) =>
      v == '1.1.9' ? 0 : 1;

  @override
  bool sessionGetToggleOptionSync(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      arg == kOptionToggleViewOnly && viewOnly;

  @override
  Future<void> sessionSetSize(
      {required SessionID sessionId,
      required int display,
      required int width,
      required int height,
      dynamic hint}) async {
    sizes[display] = (width, height);
  }

  @override
  Future<String?> sessionGetViewStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      viewStyle;
  @override
  bool isSupportMultiUiSession({required String version, dynamic hint}) => true;
  @override
  int peerGetSessionsCount(
          {required String id, required int connType, dynamic hint}) =>
      1;
  @override
  Future<String?> sessionGetOption(
          {required SessionID sessionId,
          required String arg,
          dynamic hint}) async =>
      '';
  @override
  Future<String?> sessionGetScrollStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      scrollStyle;
  @override
  Future<int?> sessionGetEdgeScrollEdgeThickness(
          {required SessionID sessionId, dynamic hint}) async =>
      null;
  @override
  String? sessionGetUseAllMyDisplaysForTheRemoteSession(
          {required SessionID sessionId, dynamic hint}) =>
      '';
  @override
  String mainGetInputSource({dynamic hint}) => 'Input source 1';
  @override
  Future<String?> sessionGetKeyboardMode(
          {required SessionID sessionId, dynamic hint}) async =>
      'map';
  @override
  bool sessionIsKeyboardModeSupported(
          {required SessionID sessionId, required String mode, dynamic hint}) =>
      true;
}

void main() {
  final binding = _ViewerBinding();

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  testWidgets('live peer info restores only the current keyboard permission',
      (tester) async {
    const id = 'keyboard-test';
    final view = FFI(null);
    final model = view.ffiModel;
    KeyboardEnabledState.init(id);
    Get.put<FFI>(view, tag: id);
    addTearDown(() {
      binding.viewOnly = false;
      Get.delete<FFI>(tag: id);
      KeyboardEnabledState.delete(id);
    });
    final enabled = KeyboardEnabledState.find(id);
    Future<void> ready({bool cached = false}) async {
      await model.handlePeerInfo({
        'version': '1.4.0',
        'username': '',
        'hostname': '',
        'platform': 'Linux',
        'current_display': '0',
        'displays': '[{"width":640,"height":480}]',
        'features': '{}',
        'resolutions': '[]',
      }, id, cached);
    }

    model.updatePermission({'keyboard': 'false'}, id);
    await ready();
    expect(enabled.value, isFalse);
    model.clearPermissions();
    await ready(cached: true);
    expect(enabled.value, isFalse);
    binding.viewOnly = true;
    await ready();
    expect(enabled.value, isTrue);
    expect(model.viewOnly, isTrue);
    expect(view.inputModel.canControlPointer, isFalse);
    expect(view.inputModel.relativeMouseMode.value, isFalse);

    binding.viewOnly = false;
    model.updatePermission({'keyboard': 'false'}, id);
    await ready();
    expect(enabled.value, isFalse);
    model.clearPermissions();
    await ready();
    expect(enabled.value, isTrue);
    expect(view.inputModel.canControlPointer, isTrue);
    view.closed = true;
    model.updatePermission({'keyboard': 'false'}, id);
    expect(enabled.value, isTrue);
    view.closed = false;
    Get.delete<FFI>(tag: id);
    Get.put<FFI>(FFI(null), tag: id);
    model.updatePermission({'keyboard': 'false'}, id);
    expect(enabled.value, isTrue);
    KeyboardEnabledState.delete(id);
    model.updatePermission({'keyboard': 'false'}, id);
    await ready();
    expect(model.keyboard, isFalse);
  });

  test('an older peer does not inherit view-only mode from another device', () {
    final view = FFI(null);
    final model = view.ffiModel;
    model.pi.version = '1.4.0';
    model.setViewOnly('previous', true);
    expect(model.viewOnly, isTrue);

    model.clear();
    model.pi.version = '1.1.9';
    model.setViewOnly('current', false);
    expect(model.viewOnly, isFalse);
    expect(view.inputModel.canControlPointer, isTrue);
  });

  testWidgets('edge scrolling keeps pointer coordinates valid at the boundary',
      (tester) async {
    final canvas = FFI(null).canvasModel;
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: SingleChildScrollView(
        controller: canvas.scrollVertical,
        child: const SizedBox(height: 1800),
      ),
    ));
    canvas.scrollVertical.addListener(canvas.updateScrollPercent);
    canvas.performEdgeScroll(Vector2(0, 1600));
    expect(canvas.scrollY, closeTo(1200 / 1800, 1e-6));

    var notifications = 0;
    canvas.addListener(() => notifications++);
    canvas.performEdgeScroll(Vector2(0, 10));
    expect(canvas.scrollX, 0);
    expect(canvas.scrollY, closeTo(1200 / 1800, 1e-6));
    expect(notifications, 0);

    canvas.performEdgeScroll(Vector2(0, -300));
    expect(canvas.scrollY, closeTo(900 / 1800, 1e-6));
    expect(notifications, 1);
  });

  test('mobile reuse starts a fresh diagnostic round', () {
    final view = FFI(null);
    final monitor = view.qualityMonitorModel;
    monitor.setConnectionDiagnostics({
      'round': '3', 'transport': 'UDP', 'direct': 'true',
      'egress': 'wifi', 'fallback': 'previous',
    });
    monitor.setFirstFrameTime({'round': '3', 'elapsed_ms': '71'});
    monitor.updateQualityStatus({
      'delay': '24', 'frame_sizes': '{"0":[640,480]}',
      'frame_times': '{}', 'auto_fps': '30', 'auto_limit': 'Display',
    });
    monitor.setConnectionDiagnostics({'round': '1', 'transport': 'TCP'});
    expect(monitor.transport, 'UDP');
    view.mobileReset();
    expect(monitor.transport, isNull);
    expect(monitor.direct, isFalse);
    expect(monitor.egressInterface, isNull);
    expect(monitor.relayReason, isNull);
    expect(monitor.firstFrameMs, isNull);
    expect(monitor.data.delay, isNull);
    expect(monitor.videoResolution, isNull);
    expect(monitor.hasFrameTimes, isFalse);
    expect(monitor.autoFps, isNull);
    expect(monitor.autoLimit, isNull);
    monitor.setConnectionDiagnostics({'round': '1', 'transport': 'TCP'});
    monitor.setFirstFrameTime({'round': '1', 'elapsed_ms': '53'});
    expect(monitor.transport, 'TCP');
    expect(monitor.firstFrameMs, 53);
  });

  test('right Alt releases independently of left Alt on focus loss', () {
    final input = FFI(null).inputModel;
    input.handleKeyDownEventModifiers(const KeyDownEvent(
      physicalKey: PhysicalKeyboardKey.altLeft,
      logicalKey: LogicalKeyboardKey.altLeft,
      timeStamp: Duration.zero,
    ));
    input.handleKeyDownEventModifiers(const KeyDownEvent(
      physicalKey: PhysicalKeyboardKey.altRight,
      logicalKey: LogicalKeyboardKey.altRight,
      timeStamp: Duration.zero,
    ));
    input.handleKeyUpEventModifiers(const KeyUpEvent(
      physicalKey: PhysicalKeyboardKey.altRight,
      logicalKey: LogicalKeyboardKey.altRight,
      timeStamp: Duration.zero,
    ));
    expect(input.alt, isTrue);
    final released = <LogicalKeyboardKey>[];
    input.toReleaseKeys.release((event) {
      released.add(event.logicalKey);
      input.handleKeyUpEventModifiers(event);
      return KeyEventResult.handled;
    });
    expect(released, [LogicalKeyboardKey.altLeft]);
    expect(input.alt, isFalse);
    expect(input.toReleaseKeys.lastLAltKeyEvent, isNull);
    expect(input.toReleaseKeys.lastRAltKeyEvent, isNull);
  });

  testWidgets('a delayed mouse bump cannot restart cancelled edge scrolling',
      (tester) async {
    final canvas = FFI(null).canvasModel;
    final bumps = <Completer<bool>>[];
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('mixin.one/flutter_multi_window_channel'),
        (call) async {
      expect(call.method, kWindowBumpMouse);
      final reply = Completer<bool>();
      bumps.add(reply);
      return reply.future;
    });
    await tester.pumpWidget(Directionality(
      textDirection: TextDirection.ltr,
      child: SingleChildScrollView(
        controller: canvas.scrollVertical,
        child: const SizedBox(height: 1800),
      ),
    ));
    canvas
      ..setDesktopViewport(const Size(800, 600), 1)
      ..updateSize()
      ..initializeEdgeScrollFallback(tester);
    addTearDown(canvas.disposeEdgeScrollFallback);
    void request() {
      canvas
        ..rearmEdgeScroll()
        ..edgeScrollMouse(400, 300)
        ..edgeScrollMouse(400, 599);
    }

    Future<void> pumpScrollFrames() async {
      await tester.pump(); // Deliver the platform reply.
      await tester.pump(const Duration(milliseconds: 16)); // Establish tick time.
      await tester.pump(const Duration(milliseconds: 16)); // Apply movement.
    }

    request();
    expect(bumps, hasLength(1));
    canvas.disableEdgeScroll();
    request();
    bumps.first.complete(false);
    await pumpScrollFrames();
    expect(canvas.scrollVertical.offset, 0);
    bumps.last.complete(false);
    await pumpScrollFrames();
    expect(canvas.scrollVertical.offset, greaterThan(0));
    final stoppedAt = canvas.scrollVertical.offset;
    canvas.disposeEdgeScrollFallback();
    await pumpScrollFrames();
    expect(canvas.scrollVertical.offset, stoppedAt);

    canvas.initializeEdgeScrollFallback(tester);
    request();
    expect(bumps, hasLength(3));
    canvas.disposeEdgeScrollFallback();
    bumps.last.complete(true);
    await pumpScrollFrames();
    expect(canvas.scrollVertical.offset, stoppedAt);
  });

  void syncSecondary(FFI view) {
    view.ffiModel.pi
      ..currentDisplay = 1
      ..isSupportMultiUiSession = true;
    view.ffiModel.handleSyncPeerInfo({
      'displays': '[{"width":1920,"height":1080},'
          '{"x":-1920,"y":-1080,"width":1920,"height":1080}]',
    }, view.sessionId, 'screen');
  }

  Offset? hit(FFI view, Offset local) {
    final point = view.inputModel.handlePointerDevicePos(
        kPointerEventKindMouse,
        local.dx + CanvasModel.leftToEdge,
        local.dy + CanvasModel.topToEdge,
        false,
        kMouseEventTypeDown);
    return point == null ? null : Offset(point.x.toDouble(), point.y.toDouble());
  }

  for (final dpr in [1.25, 1.5]) {
    for (final custom in [false, true]) {
      testWidgets('desktop layout first hit after display refresh $dpr $custom',
          (tester) async {
        final view = FFI(null);
        syncSecondary(view);
        await tester.pump();
        addTearDown(() {
          binding.viewStyle = null;
          binding.scrollStyle = null;
        });
        final style = custom ? kRemoteViewStyleCustom : kRemoteViewStyleOriginal;
        final canvas = view.canvasModel
          ..setDesktopViewport(const Size(800, 600), dpr)
          ..applyViewStyle(style,
              customScale: custom ? 1.5 : null, refreshMousePos: false);
        binding.viewStyle = style;
        binding.scrollStyle = custom ? kRemoteScrollStyleEdge : kRemoteScrollStyleBar;
        await canvas.updateScrollStyle();
        const image = ValueKey('secondary-image');
        await tester.pumpWidget(Directionality(
          textDirection: TextDirection.ltr,
          child: SingleChildScrollView(
            controller: canvas.scrollVertical,
            child: SingleChildScrollView(
              controller: canvas.scrollHorizontal,
              scrollDirection: Axis.horizontal,
              child: SizedBox(
                key: image,
                width: 1920 * canvas.scale,
                height: 1080 * canvas.scale,
              ),
            ),
          ),
        ));
        canvas.pushScrollPositionToUI(120, 60);
        await tester.pump();
        canvas.updateScrollPercent();
        const pointer = Offset(120, 60);
        final expected = const Offset(-1920, -1080) +
            const Offset(240, 120) * dpr / (custom ? 1.5 : 1.0);
        expect(hit(view, pointer), expected);
        syncSecondary(view);
        await tester.pump();
        final origin = tester.getTopLeft(find.byKey(image));
        final first = hit(view, pointer);
        await tester.pump(const Duration(milliseconds: 301));
        await tester.pump();
        expect(origin, const Offset(-120, -60));
        expect(hit(view, pointer), expected);
        expect(first, expected);
      });
    }

    testWidgets('desktop layout fits with odd pixel padding at $dpr',
        (tester) async {
      final view = FFI(null);
      syncSecondary(view);
      await tester.pump();
      binding.scrollStyle = kRemoteScrollStyleBar;
      addTearDown(() => binding.scrollStyle = null);
      final width = dpr == 1.25 ? 1927 : 1925;
      final canvas = view.canvasModel
        ..setDesktopViewport(Size(width / dpr, 1120 / dpr), dpr)
        ..applyViewStyle(kRemoteViewStyleOriginal, refreshMousePos: false);
      await canvas.updateScrollStyle();
      expect(canvas.imageOverflow.value, isFalse);
      final origin = Offset(canvas.x, canvas.y);
      expect(hit(view, origin + const Offset(100, 80) / dpr),
          const Offset(-1820, -1000));
    });
  }

  testWidgets('viewer updates a resized monitor inside the same desktop bounds',
      (tester) async {
    final view = FFI(null);
    final model = view.ffiModel;
    model.pi
      ..currentDisplay = kAllDisplayValue
      ..isSupportMultiUiSession = true;
    void sync(int height) => model.handleSyncPeerInfo({
          'displays': '[{"width":1920,"height":1080},'
              '{"x":1920,"width":1280,"height":$height}]'
        }, view.sessionId, 'screen');
    sync(1024);
    await tester.pump();
    final bounds = model.rect;
    expect(binding.sizes[1], (1280, 1024));
    model.handleSwitchDisplay({
      'display': '1',
      'x': '1920',
      'y': '0',
      'width': '1280',
      'height': '720',
      'cursor_embedded': '0',
    }, view.sessionId, 'screen');
    await tester.pump();
    expect(model.rect, bounds);
    expect(binding.sizes[1], (1280, 720));
    sync(960);
    await tester.pump();
    expect(model.rect, bounds);
    expect(binding.sizes[1], (1280, 960));
    expect(binding.sizes[0], (1920, 1080));
  });

  testWidgets('moved tabs retain the live monitor and new views choose their own',
      (tester) async {
    final source = FFI(null)..connType = ConnType.viewCamera;
    final model = source.ffiModel;
    model.cachedPeerData.peerInfo = {
      'version': '1.4.0',
      'username': '',
      'hostname': '',
      'platform': 'Linux',
      'current_display': '0',
      'displays': '[{"width":640,"height":480},{"width":1920,"height":1080}]',
      'features': '{}',
      'resolutions': '[]',
    };
    model.pi.currentDisplay = 1;
    for (final requested in <int?>[0, null]) {
      final snapshot = CachedPeerData.fromString(
          model.getWindowData(close: requested == null))!;
      expect(snapshot.selectedDisplay, 1);
      final target = FFI(null)..connType = ConnType.viewCamera;
      await target.ffiModel.handlePeerInfo(snapshot.peerInfo, 'camera', true,
          selectedDisplay: requested ?? snapshot.selectedDisplay);
      expect(target.ffiModel.pi.currentDisplay, requested ?? 1);
      expect(target.ffiModel.pi.primaryDisplay, 0);
    }
  });

  testWidgets('viewer keeps a camera frame arriving during option lookup',
      (tester) async {
    final view = FFI(null)..connType = ConnType.viewCamera;
    final model = view.ffiModel;
    final ready = model.handlePeerInfo({
      'version': '1.4.0',
      'username': '',
      'hostname': '',
      'platform': 'Linux',
      'current_display': '0',
      'displays': '[{"width":640,"height":480}]',
      'features': '{}',
      'resolutions': '[]',
    }, 'camera', false);
    final firstRect = model.pi.getDisplayRect(0);
    await view.onEvent2UIRgba();
    await ready;
    expect(firstRect?.width, 640);
    expect(model.waitForFirstImage.value, isFalse);
  });

  testWidgets('file service loss preserves reconnect over pending file actions',
      (tester) async {
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      theme: MyTheme.lightTheme,
      home: const SizedBox(),
    ));
    final view = FFI(null)..connType = ConnType.fileTransfer;
    final other = FFI(null)..connType = ConnType.fileTransfer;
    final fetcher = view.fileModel.fileFetcher;
    final otherActive = other.fileModel.fileFetcher.sessionGuard();
    final remote = view.fileModel.remoteController;
    remote.directory.value.path = '/home';
    other.fileModel.remoteController.directory.value.path = '/other';
    final creating = remote.showNameDialog();
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(EditableText), 'folder');
    await tester.tap(find.text('OK'));
    await tester.pump();
    expect(binding.created, ['/home/folder']);

    final pending = fetcher.fetchDirectory('/pending', false, false);
    final interrupted = expectLater(pending, throwsStateError);
    expect(fetcher.hasPendingRemoteRead('/pending'), isTrue);

    view.ffiModel.handleMsgBox({
      'type': 'error-manual-reconnect',
      'title': 'Connection Error',
      'text': 'File transfer service failed. Reconnect to try again.',
      'link': '',
    }, view.sessionId, 'file-test');

    await tester.pump();
    await tester.pump(const Duration(seconds: 31));
    await Future.wait([interrupted, creating]);
    expect(binding.remoteReads, ['/pending']);
    expect(fetcher.hasPendingRemoteRead('/pending'), isFalse);
    expect(remote.directoryData().canReceiveFiles, isFalse);
    expect(otherActive(), isTrue);
    expect(other.fileModel.remoteController.directory.value.path, '/other');
    expect(find.text('Reconnect'), findsOneWidget);
    view.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

  test('concurrent tabs share account and device state, never input or frames',
      () {
    final first = FFI(null);
    final other = FFI(null);
    for (final tab in [first, other]) {
      expect(tab.serverModel, same(gFFI.serverModel));
      expect(tab.userModel, same(gFFI.userModel));
      expect(tab.abModel, same(gFFI.abModel));
      expect(tab.recentPeersModel, same(gFFI.recentPeersModel));
      expect(tab.peerTabModel, same(gFFI.peerTabModel));
    }
    expect(first.inputModel, isNot(same(other.inputModel)));
    expect(first.imageModel, isNot(same(other.imageModel)));
    expect(first.fileModel, isNot(same(other.fileModel)));
    expect(first.chatModel, isNot(same(other.chatModel)));
  });

  testWidgets('filtered or newly switched lists invalidate pending actions',
      (tester) async {
    final model = gFFI.peerTabModel;
    final peers = List.generate(1000, (i) => Peer.fromJson({'id': '${i + 1}'}));
    model.setCurrentTabCachedPeers(peers);
    model.setMultiSelectionMode(true);
    model.select(peers.last);
    model.setShiftDown(true);
    model.select(peers.first);
    expect(model.selectedCount, peers.length);
    final pending = model.selectedPeers;
    expect(model.stillSelected(pending), isTrue);
    model.setCurrentTabCachedPeers(peers.sublist(4));
    expect(model.stillSelected(pending), isFalse);
    expect(model.selectedCount, 996);
    model.setShiftDown(false);
    model.setCurrentTab(1);
    expect(model.selectedCount, 0);
    expect(model.multiSelectionMode, isFalse);
    expect(model.currentTabCachedPeers, isEmpty);
    await tester.pump();
  });

  test('a password refresh does not leave an old value available for copy',
      () async {
    final model = gFFI.serverModel;
    binding.approveMode = 'password';
    binding.temporaryPassword = 'fixture';
    binding.deviceId = '100000001';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isTrue);
    expect(model.canCopyPassword, isTrue);
    binding.temporaryPassword = '';
    binding.deviceId = '';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isFalse);
    expect(model.canCopyPassword, isFalse);
    expect(model.serverPasswd.text, isNot('fixture'));
  });

  test('listeners can be removed or replaced while dispatch awaits', () async {
    const event = 'fixture-event';
    final seen = <String>[];
    platformFFI.registerEventHandler(event, 'first', (_) async {
      seen.add('first');
      await Future<void>.value();
      platformFFI.unregisterEventHandler(event, 'first');
      platformFFI.unregisterEventHandler(event, 'removed');
      platformFFI.registerEventHandler(event, 'next', (_) async {
        seen.add('new');
      }, replace: true);
    });
    platformFFI.registerEventHandler(event, 'removed', (_) async {
      seen.add('removed');
    });
    platformFFI.registerEventHandler(event, 'next', (_) async {
      seen.add('old');
    });
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first']);
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first', 'new']);
    platformFFI.unregisterEventHandler(event, 'next');
  });
}
