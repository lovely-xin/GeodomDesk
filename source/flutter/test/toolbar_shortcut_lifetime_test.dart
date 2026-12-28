import 'package:flutter/widgets.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

class _Binding extends ClientBinding {
  final writes = <String>[];

  @override
  Future<String?> sessionGetViewStyle(
          {required SessionID sessionId, dynamic hint}) async =>
      kRemoteViewStyleAdaptive;

  @override
  Future<String?> sessionGetImageQuality(
          {required SessionID sessionId, dynamic hint}) async =>
      kRemoteImageQualityBalanced;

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
