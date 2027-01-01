import 'dart:convert';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/gestures.dart' show kSecondaryMouseButton;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/peer_card.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';

import 'fixtures/client_binding.dart';
import 'fixtures/peer_menu.dart';

const _old = '123456789';
const _next = '987654321';
const _other = '234567891';
const _stored = '345678912';
const _target = ValueKey('target');

class _Binding extends ClientBinding {
  final changes = <Map<String, dynamic>>[];
  final reloads = <String>[];
  final favorites = <String>[];
  bool reject = false;

  @override
  Future<List<String>> mainGetFav({dynamic hint}) async => [...favorites];
  @override
  Future<bool> mainPeerExists({required String id, dynamic hint}) async =>
      id == _stored || id == _old;
  @override
  Future<bool> mainPeerHasPassword({required String id, dynamic hint}) async =>
      false;
  @override
  Future<String> mainGetPeerOption(
          {required String id, required String key, dynamic hint}) async =>
      '';
  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {
    reloads.add('recent');
  }
  @override
  Future<void> mainLoadFavPeers({dynamic hint}) async {
    reloads.add('favorite');
  }
  @override
  Future<void> mainSetCommon(
      {required String key, required String value, dynamic hint}) async {
    if (key != 'geodom-account-devices') return;
    changes.add(jsonDecode(value) as Map<String, dynamic>);
    if (reject) throw StateError('fixture rejected this replacement');
  }
}

void main() {
  final binding = _Binding()..visibleTabs = '[true,true,true,false,false]';
  final copied = <String>[];
  final dialog = find.byType(CustomAlertDialog);
  final field = find.descendant(of: dialog, matching: find.byType(TextField));

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    stateGlobal.isPortrait.value = false;
  });

  Future<void> showCards(WidgetTester tester,
      {PeerTabIndex tab = PeerTabIndex.recent,
      PeerUiType mode = PeerUiType.grid,
      String id = _old}) async {
    addTearDown(gFFI.dialogManager.dismissAll);
    final messenger = tester.binding.defaultBinaryMessenger;
    copied.clear();
    messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
      if (call.method == 'Clipboard.setData') {
        copied.add(call.arguments['text'] as String);
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(
        SystemChannels.platform, null));
    final peers = [
      for (final value in [_other, id])
        Peer.fromJson({'id': value, 'alias': 'Same name'}),
    ];
    peerCardUiType.value = mode;
    gFFI.peerTabModel.setCurrentTab(tab.index);
    gFFI.peerTabModel.setMultiSelectionMode(false);
    gFFI.recentPeersModel.peers = tab == PeerTabIndex.recent ? peers : [];
    gFFI.favoritePeersModel.peers = tab == PeerTabIndex.fav ? peers : [];
    gFFI.lanPeersModel.peers = tab == PeerTabIndex.lan ? peers : [];
    binding.favorites.clear();
    if (tab == PeerTabIndex.fav) binding.favorites.addAll([_other, id]);
    Widget card(Peer peer) {
      final key = peer.id == id ? _target : const ValueKey('other');
      return SizedBox(
        width: 340,
        height: mode == PeerUiType.grid ? 146 : 80,
        child: switch (tab) {
          PeerTabIndex.fav => FavoritePeerCard(key: key, peer: peer),
          PeerTabIndex.lan => DiscoveredPeerCard(key: key, peer: peer),
          _ => RecentPeerCard(key: key, peer: peer),
        },
      );
    }

    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      navigatorKey: globalKey,
      home: Scaffold(
        body: ChangeNotifierProvider.value(
          value: gFFI.peerTabModel,
          child: Column(children: peers.map(card).toList()),
        ),
      ),
    ));
    await tester.pumpAndSettle();
    binding.reject = false;
    binding.changes.clear();
    binding.reloads.clear();
  }

  Future<void> menu(WidgetTester tester, {bool more = false}) async {
    final card = find.byKey(_target);
    if (more) {
      await tester.tap(find.descendant(
          of: card, matching: find.byIcon(Icons.more_vert)));
    } else {
      await tester.tapAt(tester.getCenter(card),
          kind: PointerDeviceKind.mouse, buttons: kSecondaryMouseButton);
    }
    await tester.pumpAndSettle();
    expect(find.text('Copy ID'), findsOneWidget);
    expect(find.text('Edit ID'), findsOneWidget);
  }

  // Check that feedback is transient without tying the test to a translation.
  Future<void> expectToast(WidgetTester tester) async {
    final count = find.byType(Text).evaluate().length;
    await tester.pump(const Duration(seconds: 4));
    await tester.pumpAndSettle();
    expect(find.byType(Text).evaluate().length, lessThan(count));
  }

  for (final mode in PeerUiType.values) {
    testWidgets('$mode right click and More copy the second device in full',
        (tester) async {
      const qualified = 'Desk_A7/r@relay.example.org:21116';
      final id = mode == PeerUiType.grid ? _old : qualified;
      await showCards(tester, mode: mode, id: id);
      for (final more in [false, true]) {
        await menu(tester, more: more);
        expect(find.text('Rename'), findsOneWidget);
        await tapPeerMenuItem(tester, 'Copy ID');
        await expectToast(tester);
      }
      expect(copied, [id, id]);
      expect(binding.changes, isEmpty);
    });
  }

  testWidgets('cancelling Edit ID leaves the original device untouched',
      (tester) async {
    await showCards(tester);
    await menu(tester, more: true);
    await tapPeerMenuItem(tester, 'Edit ID');
    expect(tester.widget<TextField>(field).controller!.text, _old);
    await tester.enterText(field, _next);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(dialog, findsNothing);
    expect(binding.changes, isEmpty);
    expect(binding.reloads, isEmpty);
    expect(gFFI.recentPeersModel.peers.last.id, _old);
  });

  for (final favorite in [false, true]) {
    final action = favorite ? 'replace-favorite' : 'replace-recent';
    testWidgets('$action rejects invalid and duplicate IDs, then allows retry',
        (tester) async {
      await showCards(tester,
          tab: favorite ? PeerTabIndex.fav : PeerTabIndex.recent);
      await menu(tester, more: favorite);
      await tapPeerMenuItem(tester, 'Edit ID');
      Future<void> save(String id) async {
        await tester.enterText(field, id);
        await tester.tap(find.text('Save'));
        await tester.pumpAndSettle();
        await tester.pump(const Duration(seconds: 4));
        await tester.pumpAndSettle();
      }

      for (final invalid in ['bad!', _other, _stored]) {
        await save(invalid);
        expect(field, findsOneWidget);
        expect(binding.changes, isEmpty, reason: invalid);
      }
      binding.reject = true;
      await save(_next);
      expect(tester.widget<TextField>(field).controller!.text, _next);
      expect(binding.changes, hasLength(1));
      binding.reject = false;
      binding.reloads.clear();
      await save(_next);
      expect(dialog, findsNothing);
      expect(binding.changes, hasLength(2));
      for (final change in binding.changes) {
        expect(change['action'], action);
        expect(change['ids'], [_old, _next]);
        expect(change['sync'], isFalse);
      }
      expect(binding.reloads, containsAll(['recent', 'favorite']));
    });
  }

  testWidgets('discovered devices support copy and explain read-only edits',
      (tester) async {
    await showCards(tester, tab: PeerTabIndex.lan);
    await menu(tester);
    await tapPeerMenuItem(tester, 'Copy ID');
    await expectToast(tester);
    expect(copied, [_old]);
    await menu(tester, more: true);
    await tapPeerMenuItem(tester, 'Edit ID');
    expect(dialog, findsNothing);
    await expectToast(tester);
    expect(binding.changes, isEmpty);
  });
}
