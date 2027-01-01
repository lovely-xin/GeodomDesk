import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';
import 'package:flutter_hbb/common/widgets/peer_card.dart';
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'fixtures/client_binding.dart';
import 'fixtures/peer_menu.dart';

class _Binding extends ClientBinding {
  final submitted = <String>[];
  String token = 'fixture';
  Completer<List<String>>? pendingFavorites;
  final changes = <(String, String, String)>[];

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == 'access_token' ? token : '';
  @override
  Future<List<String>> mainGetFav({dynamic hint}) =>
      pendingFavorites?.future ?? Future.value(<String>[]);
  @override
  Future<bool> mainPeerHasPassword({required String id, dynamic hint}) async =>
      false;
  @override
  Future<void> mainSetCommon(
      {required String key, required String value, dynamic hint}) async {
    if (key != 'geodom-account-devices') return;
    final change = jsonDecode(value);
    changes.add((change['account'], change['action'], change['ids'].single));
  }
  @override
  bool isDisableAb({dynamic hint}) => false;
  @override
  Future<String> mainGetPeerOption(
          {required String id, required String key, dynamic hint}) async =>
      '';
  @override
  bool sessionGetEnableTrustedDevices(
          {required SessionID sessionId, dynamic hint}) =>
      false;
  @override
  Future<void> sessionSend2Fa(
      {required SessionID sessionId,
      required String code,
      required bool trustThisDevice,
      dynamic hint}) async {
    submitted.add(code);
  }
}

class _Book extends DummyAb {
  final writes = <List<dynamic>>[];
  Future<bool> result = Future.value(true);
  bool writable = true;

  @override
  String name() => gFFI.abModel.personalAddressBookName();
  @override
  bool canWrite() => writable;
  @override
  Future<bool> pullAbImpl({quiet = false}) async => true;
  @override
  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) {
    writes.add(List.of(tags));
    return result;
  }
}

void main() {
  final binding = _Binding()..visibleTabs = '[true,true,false,true,false]';
  setUpAll(() async {
    isTest = true;
    isMobile = true;
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    gFFI.userModel.userName.value = 'test';
    gFFI.peerTabModel.setCurrentTab(PeerTabIndex.ab.index);
    stateGlobal.isPortrait.value = true;
  });

  setUp(() {
    binding.token = 'fixture';
    binding.pendingFavorites = null;
    binding.changes.clear();
    gFFI.userModel.userName.value = 'test';
    gFFI.peerTabModel.setCurrentTab(PeerTabIndex.ab.index);
    binding.submitted.clear();
    gFFI.abModel.addressbooks.clear();
  });

  Future<void> show(WidgetTester tester, Widget child) async {
    addTearDown(gFFI.dialogManager.dismissAll);
    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      navigatorKey: globalKey,
      home: Scaffold(
          body: ChangeNotifierProvider.value(
              value: gFFI.peerTabModel, child: child)),
    ));
    await tester.pumpAndSettle();
  }

  Future<void> submitDeletionWithEnter(WidgetTester tester) async {
    // A previous overlay can leave focus on the underlying route. The dialog
    // handles Enter itself only when its scope has primary focus.
    final scope = FocusScope.of(tester.element(find.byType(AlertDialog)));
    scope.requestFocus();
    await tester.pump();
    expect(scope.hasPrimaryFocus, isTrue);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
  }

  testWidgets('deletion confirmation submits once on double click and Enter',
      (tester) async {
    await show(tester, const SizedBox());
    final response = Completer<void>();
    var calls = 0;
    deleteConfirmDialog(() async {
      calls++;
      await response.future;
    }, 'Delete selected devices?');
    await tester.pumpAndSettle();

    await tester.tap(find.text('OK'));
    await tester.tap(find.text('OK'));
    await tester.pump();
    await submitDeletionWithEnter(tester);
    await tester.pump();
    expect(calls, 1);
    await tester.tap(find.text('Cancel'));
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await tester.pump();
    expect(find.byType(CustomAlertDialog), findsOneWidget);
    response.complete();
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(calls, 1);
  });

  testWidgets('deletion confirmation allows cancellation and explicit retry',
      (tester) async {
    await show(tester, const SizedBox());
    var calls = 0;
    void confirm() => deleteConfirmDialog(() async {
          if (++calls == 1) throw StateError('delete failed');
        }, 'Delete selected devices?');

    confirm();
    await tester.pumpAndSettle();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(calls, 0);
    expect(find.byType(CustomAlertDialog), findsNothing);

    confirm();
    await tester.pumpAndSettle();
    await submitDeletionWithEnter(tester);
    await tester.pumpAndSettle();
    expect(calls, 1);
    expect(find.text('Failed'), findsOneWidget);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(calls, 2);
    expect(find.byType(CustomAlertDialog), findsNothing);
  });

  for (final key in [
    LogicalKeyboardKey.enter,
    LogicalKeyboardKey.numpadEnter
  ]) {
    testWidgets('verification $key waits for all six digits', (tester) async {
      await show(tester, const SizedBox());
      enter2FaDialog(gFFI.sessionId, gFFI.dialogManager);
      await tester.pumpAndSettle();
      final field = find.byType(TextField);
      expect(tester.widget<TextField>(field).focusNode!.hasPrimaryFocus, isTrue);
      tester.testTextInput.enterText('12345');
      await tester.pump();
      await tester.sendKeyEvent(key);
      await tester.pump();
      expect(binding.submitted, isEmpty);
      expect(field, findsOneWidget);
      await tester.enterText(field, '123456');
      await tester.sendKeyEvent(key);
      await tester.pump();
      expect(binding.submitted, ['123456']);
      gFFI.dialogManager.dismissAll();
      await tester.pumpAndSettle();
    });
  }

  _Book select() {
    final book = _Book();
    book.tags.addAll(['one', 'two']);
    book.peers.add(Peer.fromJson({'id': '123456789'})..tags = ['one']);
    final model = gFFI.abModel;
    model.addressbooks[book.name()] = book;
    model.currentName.value = book.name();
    model.legacyMode.value = book.isLegacy();
    return book;
  }

  Future<_Book> open(WidgetTester tester, {bool menuOnly = false}) async {
    final book = select();
    await show(tester, AddressBookPeerCard(peer: book.peers.single));
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.pumpAndSettle();
    if (!menuOnly) {
      await tapPeerMenuItem(tester, 'Edit Tag');
      await tester.tap(find.descendant(
          of: find.byType(CustomAlertDialog), matching: find.text('two')));
      await tester.pump();
    }
    return book;
  }

  testWidgets('cancel leaves the peer tags untouched', (tester) async {
    final book = await open(tester);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(book.writes, isEmpty);
    expect(book.peers.single.tags, ['one']);
  });

  testWidgets('an obsolete peer menu cannot start a different book edit',
      (tester) async {
    final book = await open(tester, menuOnly: true);
    final next = select();
    await tapPeerMenuItem(tester, 'Edit Tag');
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(book.writes, isEmpty);
    expect(next.writes, isEmpty);
  });

  testWidgets('switching accounts during a menu lookup cancels the popup',
      (tester) async {
    gFFI.peerTabModel.setCurrentTab(PeerTabIndex.recent.index);
    binding.pendingFavorites = Completer<List<String>>();
    await show(tester, RecentPeerCard(peer: Peer.fromJson({'id': '123456789'})));
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.pump();
    binding.token = 'replacement';
    binding.pendingFavorites!.complete([]);
    await tester.pumpAndSettle();
    expect(find.text('Add to Favorites'), findsNothing);
    expect(binding.changes, isEmpty);
  });

  testWidgets('a stale popup cannot move an earlier device into new favorites',
      (tester) async {
    gFFI.peerTabModel.setCurrentTab(PeerTabIndex.recent.index);
    Future<void> openRecent(String id) async {
      await show(tester, RecentPeerCard(peer: Peer.fromJson({'id': id})));
      await tester.tap(find.byIcon(Icons.more_vert));
      await tester.pumpAndSettle();
    }

    await openRecent('123456789');
    binding.token = 'replacement';
    gFFI.userModel.userName.value = 'other';
    await tapPeerMenuItem(tester, 'Add to Favorites');
    expect(binding.changes, isEmpty);
    await openRecent('987654321');
    await tapPeerMenuItem(tester, 'Add to Favorites');
    expect(binding.changes, [('other', 'favorite', '987654321')]);
    await tester.pump(const Duration(seconds: 4));
  });

  testWidgets('a same-name replacement book cannot receive an earlier draft',
      (tester) async {
    final book = await open(tester);
    final next = select();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.writes, isEmpty);
    expect(next.writes, isEmpty);
    expect(next.peers.single.tags, ['one']);
  });

  testWidgets('a failed tag update keeps one draft and permits one retry',
      (tester) async {
    final book = await open(tester);
    final pending = Completer<bool>();
    book.result = pending.future;
    await tester.tap(find.text('OK'));
    await tester.pump();
    await tester.tap(find.text('OK'));
    await tester.pump();
    pending.complete(false);
    await tester.pumpAndSettle();
    expect(book.writes, [
      ['one', 'two']
    ]);
    expect(find.text('push_ab_failed_tip'), findsOneWidget);
    book.result = Future.value(true);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.writes, [
      ['one', 'two'],
      ['one', 'two']
    ]);
    expect(find.byType(CustomAlertDialog), findsNothing);
  });

  testWidgets('a late tag response after cancellation stays dismissed',
      (tester) async {
    final book = await open(tester);
    final pending = Completer<bool>();
    book.result = pending.future;
    await tester.tap(find.text('OK'));
    await tester.pump();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    pending.complete(false);
    await tester.pumpAndSettle();
    expect(find.byType(CustomAlertDialog), findsNothing);
    expect(tester.takeException(), isNull);
  });

  for (final removed in [true, false]) {
    testWidgets(
        'tag save requires an existing peer in a writable book (removed=$removed)',
        (tester) async {
      final book = await open(tester);
      if (removed) {
        book.peers.clear();
      } else {
        book.writable = false;
      }
      await tester.tap(find.text('OK'));
      await tester.pumpAndSettle();
      expect(book.writes, isEmpty);
      expect(find.text('push_ab_failed_tip'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
    });
  }

  testWidgets('bulk tag callbacks can still submit an initially empty list',
      (tester) async {
    select();
    await show(tester, const SizedBox());
    final writes = <List<dynamic>>[];
    Future<void> save(List<dynamic> selected) async {
      writes.add(selected);
    }

    editAbTagDialog(List.empty(), save);
    await tester.pumpAndSettle();
    await tester.tap(find.text('two'));
    await tester.pump();
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(writes, [
      ['two']
    ]);
    expect(find.byType(CustomAlertDialog), findsNothing);
  });
}
