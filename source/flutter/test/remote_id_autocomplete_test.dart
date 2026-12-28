import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/autocomplete.dart';
import 'package:flutter_hbb/common/widgets/peer_card.dart';
import 'package:flutter_hbb/common/widgets/peer_tab_page.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/desktop/pages/connection_page.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'fixtures/client_binding.dart';
import 'fixtures/ui_preview.dart';

void main() {
  testWidgets('late history and list refresh preserve the active remote ID',
      (tester) async {
    isTest = true;
    final binding = ClientBinding();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    final visibility = VisibilityDetectorController.instance;
    final previous = visibility.updateInterval;
    visibility.updateInterval = Duration.zero;
    addTearDown(() {
      visibility.updateInterval = previous;
      return tester.binding.setSurfaceSize(null);
    });
    await preparePreviews(tester, binding);
    final page = ChangeNotifierProvider.value(
      value: gFFI.peerTabModel,
      child: const ConnectionPage(),
    );
    await renderFixture(tester, page, const Size(980, 640), MyTheme.lightTheme);
    final field = find.descendant(
        of: find.byType(RawAutocomplete<Peer>),
        matching: find.byType(TextField));
    final controller = tester.widget<TextField>(field).controller!;
    final heights = <(double, double)>[];
    void recordHeight(Finder field) {
      final text =
          find.descendant(of: field, matching: find.byType(EditableText));
      final box = InputDecorator.containerOf(tester.element(text));
      heights.add((box!.size.height, tester.getSize(field).height));
    }

    recordHeight(field);
    await tester.showKeyboard(field);
    await tester.pumpAndSettle();
    await tester.enterText(field, 'lab');
    binding.lastId.complete('987654321');
    await platformFFI.tryHandle({'name': LoadEvent.recent, 'peers': '[]'});
    await tester.pumpAndSettle();

    expect(controller.text, 'lab');
    expect(controller.selection, const TextSelection.collapsed(offset: 3));
    final peers = List.generate(
        1001,
        (i) => {
              'id': (100000001 + i).toString(),
              'platform': ['Windows', 'Linux', 'Mac OS', 'Android'][i % 4],
              'hostname': 'workstation-${i + 1}',
              'username': 'team',
              'alias': i == 0
                  ? 'Design Lab'
                  : i == 2
                      ? 'Engineering and integration workstation'
                      : 'Studio ${i + 1}',
            });
    await platformFFI.tryHandle({
      'name': LoadEvent.recent,
      'peers': jsonEncode(peers),
    });
    await tester.pumpAndSettle();
    expect(controller.text, 'lab');
    expect(controller.selection, const TextSelection.collapsed(offset: 3));
    expect(find.byType(AutocompletePeerTile), findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await tester.pump();
    await captureFixture(tester, 'devices-keyboard');
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pumpAndSettle();
    expect(controller.text.replaceAll(' ', ''), '100000001');
    await tester.enterText(field, 'Studio');
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowDown);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await tester.pumpAndSettle();
    expect(controller.text.replaceAll(' ', ''), '100000004');
    await tester.enterText(field, 'lab');
    await tester.pumpAndSettle();
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(controller.text, 'lab');
    expect(find.byType(AutocompletePeerTile), findsNothing);
    await tester.enterText(field, 'Lab');
    await tester.pumpAndSettle();
    await tester.tap(find.byType(AutocompletePeerTile));
    await tester.pumpAndSettle();
    expect(controller.text.replaceAll(' ', ''), '100000001');
    expect(find.byType(AutocompletePeerTile), findsNothing);
    final cards = find.byType(RecentPeerCard, skipOffstage: false);
    expect(cards.evaluate().length, inInclusiveRange(1, 60));
    recordHeight(field);
    await captureFixture(tester, 'devices-grid');
    final search = find.descendant(
        of: find.byType(PeerSearchBar), matching: find.byType(TextField));
    recordHeight(search);
    await tester.enterText(search, '100 000 003');
    await tester.pumpAndSettle();
    expect(cards, findsOneWidget);
    expect(gFFI.peerTabModel.currentTabCachedPeers.single.id, '100000003');
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pumpAndSettle();
    expect(gFFI.peerTabModel.currentTabCachedPeers, hasLength(1001));
    expect(controller.text.replaceAll(' ', ''), '100000001');

    peerCardUiType.value = PeerUiType.tile;
    await renderFixture(tester, page, const Size(320, 500), MyTheme.darkTheme,
        scale: 1.3);
    await tester.pumpAndSettle();
    expect(cards.evaluate().length, inInclusiveRange(1, 30));
    recordHeight(field);
    await captureFixture(tester, 'devices-compact-dark');
    peerCardUiType.value = PeerUiType.list;
    await renderFixture(tester, page, const Size(660, 480), MyTheme.lightTheme);
    await tester.pumpAndSettle();
    await captureFixture(tester, 'devices-list');
    await tester.drag(find.byType(ListView).last, const Offset(0, -320));
    await tester.pumpAndSettle();
    expect(cards.evaluate().length, inInclusiveRange(1, 40));
    final list = tester.widget<ListView>(find.byType(ListView).last).controller!;
    expect(list.offset, greaterThan(0));
    peerSearchText.value = 'Studio';
    await tester.pumpAndSettle();
    expect(gFFI.peerTabModel.currentTabCachedPeers, hasLength(999));
    expect(list.offset, 0);
    clearPeerSearch();
    await tester.pumpAndSettle();
    final clear =
        find.descendant(of: field, matching: find.byIcon(Icons.close_rounded));
    await tester.tap(clear);
    await tester.pumpAndSettle();
    expect(controller.text, isEmpty);
    expect(tester.widget<TextField>(field).focusNode!.hasFocus, isTrue);
    expect(clear, findsNothing);
    recordHeight(field);
    for (final (painted, available) in heights) {
      expect(painted, closeTo(available, 1), reason: 'Field heights: $heights');
    }
    await tester.pumpWidget(const SizedBox.shrink());
    await tester.pump(const Duration(seconds: 1));
    expect(tester.takeException(), isNull);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
