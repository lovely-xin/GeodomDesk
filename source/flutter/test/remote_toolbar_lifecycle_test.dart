import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart'
    show getVirtualDisplayMenuChildren;
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/remote_toolbar.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/models/input_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';
import 'package:uuid/uuid.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final options = <String>[];
  final toggles = <(int, bool)>[];
  final resolutions = <(SessionID, int, int, int)>[];
  Completer<String?>? pendingFraction;
  Completer<void>? pendingResolution;
  bool wayland = false;
  String viewStyle = kRemoteViewStyleOriginal;

  @override
  Future<String?> sessionGetOption(
      {required SessionID sessionId, required String arg, dynamic hint}) async {
    options.add(arg);
    if (arg == kOptionRemoteMenubarFraction && pendingFraction != null) {
      return pendingFraction!.future;
    }
    return '0.25';
  }

  @override
  Future<bool?> sessionGetToggleOption(
          {required SessionID sessionId,
          required String arg,
          dynamic hint}) async =>
      arg == kOptionHideToolbar;

  @override
  Future<void> sessionPeerOption(
      {required SessionID sessionId,
      required String name,
      required String value,
      dynamic hint}) async {}

  @override
  String mainGetMainDisplay({dynamic hint}) => '{"w":800,"h":600}';

  @override
  bool mainCurrentIsWayland({dynamic hint}) => wayland;

  @override
  Future<String?> sessionGetViewStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      viewStyle;

  @override
  Future<void> sessionToggleVirtualDisplay(
      {required SessionID sessionId,
      required int index,
      required bool on,
      dynamic hint}) async {
    toggles.add((index, on));
  }

  @override
  Future<void> sessionChangeResolution(
      {required SessionID sessionId,
      required int display,
      required int width,
      required int height,
      dynamic hint}) async {
    resolutions.add((sessionId, display, width, height));
    await pendingResolution?.future;
  }
}

class _Model extends FfiModel {
  _Model(super.parent);

  @override
  int connectionAttempt = 1;

  @override
  Rect? get rect => pi.getDisplayRect(pi.currentDisplay);

  void reportMode(int width, int height) {
    pi.displays.first
      ..width = width
      ..height = height;
    notifyListeners();
  }
}

class _Session extends Fake implements FFI {
  @override
  final id = 'peer';
  @override
  final sessionId = const Uuid().v4obj();
  @override
  int sessionEpoch = 1;
  @override
  bool closed = false;
  @override
  late final _Model ffiModel = _Model(WeakReference(this));
  @override
  late final canvasModel = CanvasModel(WeakReference(this));
  @override
  late final inputModel = InputModel(WeakReference(this));
  @override
  late final dialogManager = OverlayDialogManager(this);
}

const _window = MethodChannel('mixin.one/flutter_multi_window');
const _screen = MethodChannel('flutter/windowsize');
const _windowInfo = {
  'frame': [0.0, 0.0, 800.0, 600.0],
  'scaleFactor': 1.0,
  'screen': {
    'frame': [0.0, 0.0, 1920.0, 1080.0],
    'visibleFrame': [0.0, 0.0, 1920.0, 1040.0],
    'scaleFactor': 1.0,
  },
};

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger =
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final binding = _Binding();
  final writes = <MethodCall>[];
  late _Session session;
  late DesktopTabController tabs;
  late ScreenAdjustor adjustor;
  Completer<bool>? maximized;
  int maximizeQueries = 0;

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });
  setUp(() {
    session = _Session();
    session.ffiModel.pi
      ..isSet.value = true
      ..resolutions = [Resolution(640, 480), Resolution(800, 600)]
      ..displays.add(Display()
        ..width = 640
        ..height = 480);
    Get.put<FFI>(session, tag: session.id);
    tabs = Get.put(DesktopTabController(tabType: DesktopTabType.remoteScreen));
    tabs.state.value.tabs.add(TabInfo(
        key: session.id, label: session.id, page: SizedBox(key: UniqueKey())));
    RemoteCountState.init();
    stateGlobal.setWindowId(7);
    adjustor = ScreenAdjustor(
      id: session.id,
      ffi: session,
      cbExitFullscreen: () => fail('Automatic adjustment left fullscreen'),
    );
    writes.clear();
    binding.options.clear();
    binding.toggles.clear();
    binding.resolutions.clear();
    binding.wayland = false;
    binding.viewStyle = kRemoteViewStyleOriginal;
    binding.pendingFraction = null;
    binding.pendingResolution = null;
    maximized = null;
    maximizeQueries = 0;
    messenger.setMockMethodCallHandler(_screen, (_) async => _windowInfo);
    messenger.setMockMethodCallHandler(_window, (call) async {
      if (call.method == 'getFrame') {
        return {'x': 0.0, 'y': 0.0, 'width': 800.0, 'height': 600.0};
      }
      if (call.method == 'isMaximized') {
        maximizeQueries++;
        return maximized == null ? false : await maximized!.future;
      }
      writes.add(call);
      return null;
    });
  });
  tearDown(() {
    messenger.setMockMethodCallHandler(_window, null);
    messenger.setMockMethodCallHandler(_screen, null);
    stateGlobal.setWindowId(-1);
    Get.reset();
  });

  Widget menu() => MaterialApp(
      theme: MyTheme.lightTheme,
      home: Scaffold(body: MenuBar(children: [adjustor.resolutionsMenu()])));

  void applyResolution() => session.ffiModel.reportMode(800, 600);

  Future<void> openNestedMenu(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      home: Scaffold(
        body: MenuBar(children: [
          SubmenuButton(
            menuChildren: [adjustor.resolutionsMenu()],
            child: const Text('Display'),
          ),
        ]),
      ),
    ));
    for (final name in ['Display', 'Resolution']) {
      await tester.tap(find.text(name));
      await tester.pumpAndSettle();
    }
  }

  testWidgets('a nested resolution choice survives the parent menu closing',
      (tester) async {
    await openNestedMenu(tester);
    await tester.tap(find.text('800x600'));
    await tester.pumpAndSettle();
    expect(find.text('Resolution'), findsNothing);
    expect(binding.resolutions, [(session.sessionId, 0, 800, 600)]);
    session.ffiModel.reportMode(640, 480);
    await tester.pump();
    expect(writes, isEmpty);
    applyResolution();
    await tester.pump();
    expect(writes.single.method, 'setFrame');
  });

  testWidgets('a resolution click cannot follow a reconnect to a new attempt',
      (tester) async {
    await openNestedMenu(tester);
    await tester.tap(find.text('800x600'));
    session.ffiModel.connectionAttempt++;
    await tester.pumpAndSettle();
    expect(binding.resolutions, isEmpty);
  });

  void reportDisplays(String data) {
    session.ffiModel.handlePlatformAdditions(
        {'platform_additions': data}, session.sessionId, session.id);
  }

  Widget virtualMenu(String driver, String data) {
    PrivacyModeState.init(session.id);
    session.ffiModel.pi
      ..platform = kPeerPlatformWindows
      ..platformAdditions[kPlatformAdditionsIsInstalled] = true
      ..platformAdditions[kPlatformAdditionsIddImpl] = driver;
    reportDisplays(data);
    return MaterialApp(
      theme: MyTheme.lightTheme,
      home: Scaffold(
        body: Column(
          children: getVirtualDisplayMenuChildren(session, session.id, null),
        ),
      ),
    );
  }

  testWidgets('an open virtual display menu follows the last Amyuni slot',
      (tester) async {
    const three = '{"amyuni_virtual_displays":3}';
    await tester.pumpWidget(virtualMenu('amyuni_idd', three));
    final add = find.widgetWithIcon(TextButton, Icons.add);
    expect(tester.widget<TextButton>(add).onPressed, isNotNull);
    reportDisplays('{"amyuni_virtual_displays":4}');
    await tester.pump();
    expect(find.text('4'), findsOneWidget);
    expect(tester.widget<TextButton>(add).onPressed, isNull);
    reportDisplays(three);
    await tester.pump();
    expect(find.text('3'), findsOneWidget);
    await tester.tap(add);
    expect(binding.toggles, [(0, true)]);
  });

  testWidgets('a virtual display checkbox tracks another viewer',
      (tester) async {
    const three = '{"rustdesk_virtual_displays":[1,2,3]}';
    await tester.pumpWidget(virtualMenu('rustdesk_idd', three));
    CkbMenuButton fourth() =>
        tester.widget<CkbMenuButton>(find.byType(CkbMenuButton).last);
    expect(fourth().value, isFalse);
    reportDisplays('{"rustdesk_virtual_displays":[1,2,3,4]}');
    await tester.pump();
    expect(fourth().value, isTrue);
    reportDisplays(three);
    await tester.pump();
    expect(fourth().value, isFalse);
    fourth().onChanged!(true);
    expect(binding.toggles, [(4, true)]);
  });

  testWidgets('virtual display actions expire when the connection changes',
      (tester) async {
    await tester.pumpWidget(
        virtualMenu('amyuni_idd', '{"amyuni_virtual_displays":3}'));
    final add =
        tester.widget<TextButton>(find.widgetWithIcon(TextButton, Icons.add));
    final removeAll = tester.widget<MenuButton>(find.byType(MenuButton));
    session.ffiModel.connectionAttempt++;
    add.onPressed!();
    removeAll.onPressed!();
    expect(binding.toggles, isEmpty);
  });

  testWidgets('custom size outlives virtual display menu fields',
      (tester) async {
    session.ffiModel.pi.displays.first
      ..originalWidth = kVirtualDisplayResolutionValue
      ..originalHeight = kVirtualDisplayResolutionValue;
    await openNestedMenu(tester);
    await tester.enterText(find.byType(TextField).first, '720');
    await tester.enterText(find.byType(TextField).last, '540');
    await tester.tap(find.textContaining('resolution_custom_tip'));
    await tester.pumpAndSettle();
    expect(binding.resolutions, [(session.sessionId, 0, 720, 540)]);
    await tester.pump(const Duration(seconds: 3));
    expect(writes, isEmpty);
    await openNestedMenu(tester);
    final selected = tester
        .widgetList<RdoMenuButton<String>>(find.byType(RdoMenuButton<String>))
        .singleWhere((item) => item.value == item.groupValue);
    expect(selected.value, '640x480');
  });

  testWidgets('match local appears on first open and resizes after dismissal',
      (tester) async {
    binding.pendingResolution = Completer<void>();
    await tester.pumpWidget(menu());
    await tester.tap(find.text('Resolution'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('resolution_fit_local_tip 800x600'));
    await tester.pumpWidget(const SizedBox());
    expect(binding.resolutions, [(session.sessionId, 0, 800, 600)]);
    applyResolution();
    expect(writes, isEmpty);
    binding.pendingResolution!.complete();
    await tester.pump();
    expect(writes.single.method, 'setFrame');
    expect(writes.single.arguments['windowId'], 7);
  });

  testWidgets('a late Wayland screen result is ignored after menu disposal',
      (tester) async {
    binding.wayland = true;
    final info = Completer<dynamic>();
    messenger.setMockMethodCallHandler(_screen, (_) => info.future);
    await tester.pumpWidget(menu());
    await tester.pumpWidget(const SizedBox());
    info.complete(_windowInfo);
    await tester.pump();
    expect(tester.takeException(), isNull);
    expect(writes, isEmpty);
  });

  for (final transition in [
    'display',
    'attempt',
    'page',
    'session',
    'closed'
  ]) {
    testWidgets('a pending resize is dropped on a change of $transition',
        (tester) async {
      final pending = adjustor.changeResolution(800, 600);
      await tester.pump();
      applyResolution();
      expect(binding.resolutions, hasLength(1));
      switch (transition) {
        case 'display':
          session.ffiModel.pi.displays.add(session.ffiModel.pi.displays.first);
          session.ffiModel.pi.currentDisplay = 1;
          break;
        case 'attempt':
          session.ffiModel.connectionAttempt++;
          break;
        case 'page':
          tabs.state.value.tabs[0] = TabInfo(
              key: session.id,
              label: session.id,
              page: SizedBox(key: UniqueKey()));
          break;
        case 'session':
          Get.delete<FFI>(tag: session.id);
          Get.put<FFI>(_Session(), tag: session.id);
          break;
        case 'closed':
          session.closed = true;
          break;
      }
      await tester.pump(const Duration(seconds: 3));
      await pending;
      expect(writes, isEmpty);
    });
  }

  for (final change in [
    'session',
    kRemoteViewStyleAdaptive,
    kRemoteViewStyleCustom
  ]) {
    testWidgets('cancels a pending automatic resize on $change',
        (tester) async {
      maximized = Completer<bool>();
      final pending = adjustor.changeResolution(800, 600);
      await tester.pump();
      applyResolution();
      await tester.pump();
      expect(maximizeQueries, 1);
      if (change == 'session') {
        session.sessionEpoch++;
      } else {
        binding.viewStyle = change;
      }
      maximized!.complete(false);
      await tester.pump();
      await pending;
      expect(writes, isEmpty);
    });
  }

  testWidgets('only the last request can resize a normal window',
      (tester) async {
    final first = adjustor.changeResolution(800, 600);
    await tester.pump();
    final last = adjustor.changeResolution(800, 600);
    await tester.pump();
    applyResolution();
    await tester.pump(const Duration(seconds: 3));
    await Future.wait([first, last]);
    expect(writes.single.method, 'setFrame');
    expect(maximizeQueries, 1);
  });

  testWidgets('automatic sizing leaves maximized windows alone',
      (tester) async {
    maximized = Completer<bool>()..complete(true);
    final pending = adjustor.changeResolution(800, 600);
    await tester.pump();
    applyResolution();
    await tester.pump(const Duration(seconds: 3));
    await pending;
    expect(maximizeQueries, 1);
    expect(writes, isEmpty);
  });

  late Function(bool) onImage;
  Widget toolbar(ToolbarState state) => MaterialApp(
          home: RemoteToolbar(
        id: session.id,
        ffi: session,
        state: state,
        onEnterOrLeaveImageSetter: (_, callback) => onImage = callback,
        onEnterOrLeaveImageCleaner: (_) {},
        setRemoteState: (callback) => callback(),
      ));

  testWidgets('disposing during the first option read cancels pending work',
      (tester) async {
    final state = ToolbarState();
    binding.pendingFraction = Completer<String?>();
    await tester.pumpWidget(toolbar(state));
    expect(binding.options, [kOptionRemoteMenubarFraction]);
    onImage(true);
    await tester.pumpWidget(const SizedBox());
    binding.pendingFraction!.complete('0.3');
    await tester.pump();
    await tester.pump(const Duration(seconds: 6));
    expect(binding.options, [kOptionRemoteMenubarFraction]);
    expect(state.collapse.value, isFalse);
    expect(tester.takeException(), isNull);
  });

  testWidgets('live auto-hide still collapses an unpinned toolbar',
      (tester) async {
    final state = ToolbarState();
    await tester.pumpWidget(toolbar(state));
    await tester.pumpAndSettle();
    onImage(true);
    await tester.pump(const Duration(seconds: 4));
    expect(state.collapse.value, isFalse);
    await tester.pump(const Duration(seconds: 1));
    expect(state.collapse.value, isTrue);
  });

  testWidgets('docking is retained only for the same page', (tester) async {
    final state = ToolbarState();
    await tester.pumpWidget(toolbar(state));
    await tester.pumpAndSettle();
    expect(binding.options,
        [kOptionRemoteMenubarFraction, 'remote-menubar-drag-x']);
    await tester.pumpWidget(const SizedBox());
    binding.options.clear();
    await tester.pumpWidget(toolbar(state));
    await tester.pumpAndSettle();
    expect(binding.options, isEmpty);
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(toolbar(ToolbarState()));
    await tester.pumpAndSettle();
    expect(binding.options,
        [kOptionRemoteMenubarFraction, 'remote-menubar-drag-x']);
  });
}
