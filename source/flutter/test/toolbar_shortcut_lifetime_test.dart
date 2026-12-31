import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/mobile/pages/remote_page.dart' show getResolutionMenu;
import 'package:flutter_hbb/models/model.dart' show Display, Resolution;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final writes = <String>[];
  String imageQuality = kRemoteImageQualityBalanced;
  Completer<Int32List?>? pendingCustom;
  Completer<void>? customWrite;
  int customValue = 65;

  @override
  Future<Int32List?> sessionGetCustomImageQuality(
      {required SessionID sessionId, dynamic hint}) async {
    if (pendingCustom != null) return pendingCustom!.future;
    return Int32List.fromList([customValue]);
  }

  @override
  Future<void> sessionSetCustomImageQuality(
      {required SessionID sessionId, required int value, dynamic hint}) async {
    await customWrite?.future;
    customValue = value;
    imageQuality = kRemoteImageQualityCustom;
    writes.add('quality=$value');
  }

  @override
  Future<void> sessionSetCustomFps(
      {required SessionID sessionId, required int fps, dynamic hint}) async {
    writes.add('fps=$fps');
  }

  @override
  Future<String?> sessionGetViewStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      kRemoteViewStyleAdaptive;

  @override
  Future<String?> sessionGetImageQuality(
          {required SessionID sessionId, dynamic hint}) async =>
      imageQuality;

  @override
  Future<String> sessionAlternativeCodecs(
          {required SessionID sessionId, dynamic hint}) async =>
      '{"vp8":true}';

  @override
  Future<String?> sessionGetOption(
          {required SessionID sessionId,
          required String arg,
          dynamic hint}) async =>
      'vp8';

  @override
  bool sessionIsMultiUiSession({required SessionID sessionId, dynamic hint}) =>
      false;
  @override
  bool sessionGetToggleOptionSync(
          {required SessionID sessionId, required String arg, dynamic hint}) =>
      false;
  @override
  int versionToNumber({required String v, dynamic hint}) => 1;
  @override
  bool mainHasFileClipboard({dynamic hint}) => false;
  @override
  bool mainCurrentIsWayland({dynamic hint}) => false;
  @override
  String mainGetDisplays({dynamic hint}) => '[]';

  @override
  Future<void> sessionSetViewStyle(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
    writes.add(value);
  }

  @override
  Future<void> sessionSetImageQuality(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
    imageQuality = value;
    writes.add(value);
  }

  @override
  Future<void> sessionPeerOption(
      {required SessionID sessionId,
      required String name,
      required String value,
      dynamic hint}) async {
    writes.add(value);
  }

  @override
  Future<void> sessionToggleOption(
      {required SessionID sessionId,
      required String value,
      dynamic hint}) async {
    writes.add(value);
  }

  @override
  Future<void> sessionChangePreferCodec(
      {required SessionID sessionId, dynamic hint}) async {}
}

void main() {
  final binding = _Binding();
  const id = 'peer';
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });
  setUp(() {
    gFFI.id = id;
    initSharedStates(id);
    binding.pendingCustom = null;
    binding.customWrite = null;
    binding.customValue = 65;
    binding.imageQuality = kRemoteImageQualityBalanced;
    binding.writes.clear();
  });
  tearDown(() {
    gFFI.shortcutModel.clear();
    Get.reset();
  });

  const actions = [
    kShortcutActionViewModeOriginal,
    kShortcutActionImageQualityBest,
    kShortcutActionCodecAuto,
    kShortcutActionToggleShowRemoteCursor,
    kShortcutActionToggleMute,
  ];

  Future<BuildContext> showSettings(WidgetTester tester) async {
    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      navigatorKey: globalKey,
      home: const Scaffold(body: SizedBox()),
    ));
    return tester.element(find.byType(Scaffold));
  }

  testWidgets('resolution actions follow permission and the selected display',
      (tester) async {
    final model = gFFI.ffiModel;
    addTearDown(() {
      model.setViewOnly(id, false);
      model.clear();
    });
    model.pi
      ..version = '1.5.5'
      ..currentDisplay = 0
      ..displays.add(Display())
      ..resolutions = [Resolution(1920, 1080), Resolution(1600, 900)];
    final menu = getResolutionMenu(gFFI);
    expect(menu, isNotNull);
    model.updatePermission({'keyboard': 'false'}, id);
    expect(getResolutionMenu(gFFI), isNull);
    model.updatePermission({'keyboard': 'true'}, id);
    model.setViewOnly(id, true);
    expect(getResolutionMenu(gFFI), isNull);
    model.setViewOnly(id, false);
    expect(getResolutionMenu(gFFI), isNotNull);
    model.pi.currentDisplay = kAllDisplayValue;
    expect(getResolutionMenu(gFFI), isNull);
    menu!.onPressed?.call();
    expect(gFFI.dialogManager.hasAny, isFalse);
  });

  testWidgets('a preset supersedes loading a custom setting',
      (tester) async {
    final context = await showSettings(tester);
    binding.pendingCustom = Completer<Int32List?>();
    final menu = await toolbarImageQuality(context, id, gFFI);
    menu.last.onChanged!(kRemoteImageQualityCustom);
    await tester.pump();
    menu.first.onChanged!(kRemoteImageQualityBest);
    binding.pendingCustom!.complete(Int32List.fromList([65]));
    await tester.pumpAndSettle();
    expect(binding.writes, [kRemoteImageQualityBest]);
    expect(gFFI.dialogManager.hasAny, isFalse);
  });

  testWidgets('a delayed custom editor cannot take focus from another remote tab',
      (tester) async {
    final context = await showSettings(tester);
    final tabs =
        Get.put(DesktopTabController(tabType: DesktopTabType.remoteScreen));
    for (final peer in [id, 'other']) {
      tabs.state.value.tabs
          .add(TabInfo(key: peer, label: peer, page: const SizedBox()));
    }
    final menu = await toolbarImageQuality(context, id, gFFI);
    binding.customWrite = Completer<void>();
    menu.last.onChanged!(kRemoteImageQualityCustom);
    await tester.pump();
    tabs.state.value.selected = 1;
    binding.customWrite!.complete();
    await tester.pumpAndSettle();
    expect(binding.writes, ['quality=65', 'fps=30']);
    expect(gFFI.dialogManager.hasAny, isFalse);
    expect(find.byType(Slider), findsNothing);
  });

  testWidgets('a preset wins over an unfinished custom quality write',
      (tester) async {
    final context = await showSettings(tester);
    final menu = await toolbarImageQuality(context, id, gFFI);
    binding.customWrite = Completer<void>();
    menu.last.onChanged!(kRemoteImageQualityCustom);
    await tester.pump();
    menu.first.onChanged!(kRemoteImageQualityBest);
    await tester.pump();
    expect(binding.writes, isEmpty);
    binding.customWrite!.complete();
    await tester.pumpAndSettle();
    expect(binding.writes, ['quality=65', kRemoteImageQualityBest]);
    expect(gFFI.dialogManager.hasAny, isFalse);
  });

  testWidgets('the selected custom radio opens its editor again',
      (tester) async {
    final chosen = <String?>[];
    await tester.pumpWidget(MaterialApp(
      home: Scaffold(
        body: Column(
          children: mobileImageQualityChoices([
            TRadioMenu<String>(
              child: const Text('Custom'),
              value: kRemoteImageQualityCustom,
              groupValue: kRemoteImageQualityCustom,
              onChanged: chosen.add,
            ),
          ]),
        ),
      ),
    ));
    await tester.tap(find.text('Custom'));
    expect(chosen, [kRemoteImageQualityCustom]);
    await tester.pumpAndSettle();
  });

  testWidgets('custom quality is sent on selection and on slider release',
      (tester) async {
    final context = await showSettings(tester);
    final menu = await toolbarImageQuality(context, id, gFFI);
    menu.last.onChanged!(kRemoteImageQualityCustom);
    await tester.pumpAndSettle();
    expect(binding.writes, ['quality=65', 'fps=30']);
    final slider = tester.widget<Slider>(find.byType(Slider).first);
    binding.customWrite = Completer<void>();
    slider.onChanged!(75);
    slider.onChangeEnd!(75);
    await tester.tap(find.text('Close'));
    await tester.pumpAndSettle();
    expect(gFFI.dialogManager.hasAny, isFalse);
    menu.last.onChanged!(kRemoteImageQualityCustom);
    await tester.pump();
    binding.customWrite!.complete();
    await tester.pumpAndSettle();
    expect(binding.writes.last, 'quality=75');
    expect(tester.widget<Slider>(find.byType(Slider).first).value, 75);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(gFFI.dialogManager.hasAny, isFalse);
    menu.first.onChanged!(kRemoteImageQualityBest);
    await tester.pump(const Duration(seconds: 2));
    expect(binding.writes,
        ['quality=65', 'fps=30', 'quality=75', kRemoteImageQualityBest]);
  });

  testWidgets('text clarity is the best preset and keeps the current scale',
      (tester) async {
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    final options = await toolbarImageQuality(context, id, gFFI);
    final clarity = options.singleWhere((option) =>
        (option.child as Text).data!.contains(translate('Text clarity')));
    expect(clarity.value, kRemoteImageQualityBest);
    expect(clarity.groupValue, kRemoteImageQualityBalanced);
    clarity.onChanged!(clarity.value);
    await tester.pump();
    expect(binding.writes, [kRemoteImageQualityBest]);
    final reopened = await toolbarImageQuality(context, id, gFFI);
    final selected = reopened.singleWhere((e) => e.value == e.groupValue);
    expect(selected.value, kRemoteImageQualityBest);
  });

  testWidgets('old display reads cannot overwrite the new shortcut handlers',
      (tester) async {
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    final pending = [
      toolbarViewStyle(context, id, gFFI),
      toolbarImageQuality(context, id, gFFI),
      toolbarCodec(context, id, gFFI),
      toolbarCursor(context, id, gFFI),
      toolbarDisplayToggle(context, id, gFFI),
    ];
    // Reconnect with the same peer and native session before the reads return.
    gFFI.ffiModel.clear();
    final fired = <String>[];
    for (final action in actions) {
      gFFI.shortcutModel.register(action, () => fired.add(action));
    }
    final results = await Future.wait(pending);
    for (final action in actions) {
      gFFI.shortcutModel.onTriggered(action);
    }
    await tester.pump();
    expect(fired, actions);
    expect(binding.writes, isEmpty);
    expect(results, everyElement(isEmpty));
  });

  testWidgets('a late cursor read does not look up a disposed peer',
      (tester) async {
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    final pending = toolbarCursor(context, id, gFFI);
    gFFI.ffiModel.clear();
    removeSharedStates(id);
    expect(await pending, isEmpty);
  });

  testWidgets('new menu callbacks work and expire on the next connection',
      (tester) async {
    await tester.pumpWidget(const SizedBox());
    final context = tester.element(find.byType(SizedBox));
    final quality = await toolbarImageQuality(context, id, gFFI);
    final codec = await toolbarCodec(context, id, gFFI);
    final cursor = await toolbarCursor(context, id, gFFI);
    final display = await toolbarDisplayToggle(context, id, gFFI);
    final style = await toolbarViewStyle(context, id, gFFI);
    gFFI.shortcutModel.onTriggered(kShortcutActionImageQualityBest);
    await tester.pump();
    expect(binding.writes, [kRemoteImageQualityBest]);
    gFFI.ffiModel.clear();
    quality.first.onChanged!(kRemoteImageQualityLow);
    codec.first.onChanged!('vp8');
    cursor.first.onChanged!(true);
    display
        .firstWhere((e) => e.actionId == kShortcutActionToggleMute)
        .onChanged!(true);
    style.first.onChanged!(kRemoteViewStyleOriginal);
    await tester.pump();
    expect(binding.writes, [kRemoteImageQualityBest]);
  });
}
