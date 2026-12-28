import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/address_book.dart';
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

class _Binding extends ClientBinding {
  String account = 'first';

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name.replaceAll('{', '').replaceAll('}', '');
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == 'access_token' ? account : '';
  @override
  bool isDisableAb({dynamic hint}) => false;
  @override
  Future<String> mainGetPeerOption(
          {required String id, required String key, dynamic hint}) async =>
      '';
}

class _LegacyBook extends LegacyAb {
  Future<bool> result = Future.value(false);
  @override
  bool canWrite() => true;
  @override
  Future<bool> pushAb({bool toastIfFail = true, bool toastIfSucc = true}) =>
      result;
}

class _Book extends DummyAb {
  bool writable = true;
  int refreshes = 0;
  final notes = <String>[];
  Future<bool> result = Future.value(false);
  @override
  String name() => gFFI.abModel.personalAddressBookName();
  @override
  bool canWrite() => writable;
  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    refreshes++;
    return true;
  }

  @override
  Future<bool> changeNote({required String id, required String note}) {
    notes.add(note);
    return result;
  }

  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    notes.add(ps.single['note'] as String);
    return await result ? null : 'rejected';
  }
}

void main() {
  final binding = _Binding()..visibleTabs = '[true,true,false,true,false]';
  const id = '123456789';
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

  void select(BaseAb book) {
    final model = gFFI.abModel;
    book.peers.add(Peer.fromJson({'id': id, 'note': 'existing note'}));
    model.addressbooks[book.name()] = book;
    model.currentName.value = book.name();
    model.legacyMode.value = book.isLegacy();
  }

  setUp(() {
    binding.account = 'first';
    gFFI.abModel.addressbooks.clear();
  });

  Future<void> show(WidgetTester tester, Widget child) async {
    addTearDown(gFFI.dialogManager.dismissAll);
    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      navigatorKey: globalKey,
      home: Scaffold(
        body: ChangeNotifierProvider.value(
            value: gFFI.peerTabModel, child: child),
      ),
    ));
    await tester.pumpAndSettle();
  }

  Future<void> openEditor(WidgetTester tester) async {
    await show(tester, const SizedBox());
    editAbPeerNoteDialog(id);
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), 'draft');
  }

  Future<void> openAdd(WidgetTester tester) async {
    await show(tester, const AddressBook());
    await tester.tap(find.byIcon(Icons.more_vert).first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Add ID'));
    await tester.pumpAndSettle();
  }

  testWidgets('legacy address book keeps notes visible without an edit action',
      (tester) async {
    final book = _LegacyBook();
    select(book);
    await show(tester, AddressBookPeerCard(peer: book.peers.single));
    expect(find.textContaining('existing note'), findsOneWidget);
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.pumpAndSettle();
    expect(find.text('Rename'), findsOneWidget);
    expect(find.text('Edit note'), findsNothing);
  });

  testWidgets('legacy add omits notes and permits retry after a failed upload',
      (tester) async {
    final book = _LegacyBook();
    select(book);
    await openAdd(tester);
    expect(find.byType(TextField), findsNWidgets(2));
    await tester.enterText(find.byType(TextField).first, '987654321');
    await tester.enterText(find.byType(TextField).last, 'my desk');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(find.text('push_ab_failed_tip'), findsOneWidget);
    expect(find.text('my desk'), findsOneWidget);
    expect(book.peers.single.id, id);
    book.result = Future.value(true);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(find.text('Add ID'), findsNothing);
    expect(book.peers.last.alias, 'my desk');
  });

  testWidgets('modern add keeps the note through validation and upload retry',
      (tester) async {
    final book = _Book();
    select(book);
    await openAdd(tester);
    final fields = find.descendant(
        of: find.byType(CustomAlertDialog), matching: find.byType(TextField));
    expect(fields, findsNWidgets(3));
    await tester.enterText(fields.last, 'a new note');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(find.text('Invalid ID'), findsOneWidget);
    await tester.enterText(fields.first, '987654321');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(find.text('rejected'), findsOneWidget);
    book.result = Future.value(true);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.notes, ['a new note', 'a new note']);
    expect(find.text('Add ID'), findsNothing);
  });

  test('failed legacy add never removes a refreshed row with the same ID',
      () async {
    final pending = Completer<bool>();
    final book = _LegacyBook()..result = pending.future;
    final add = book.addPeers([
      {'id': id}
    ]);
    final refreshed = Peer.fromJson({'id': id, 'alias': 'refreshed'});
    book.peers.value = [refreshed];
    pending.complete(false);
    expect(await add, isNotNull);
    expect(book.peers.single, same(refreshed));
  });

  test('failed legacy add keeps concurrent edits to a newly added row',
      () async {
    final pending = Completer<bool>();
    final book = _LegacyBook()..result = pending.future;
    final add = book.addPeers([
      {'id': id}
    ]);
    book.peers.single.alias = 'updated';
    pending.complete(false);
    expect(await add, isNotNull);
    expect(book.peers.single.alias, 'updated');
  });

  test(
      'an old add result never refreshes a new account with the same book name',
      () async {
    final pending = Completer<bool>();
    select(_Book()..result = pending.future);
    final add = gFFI.abModel
        .addIdToCurrent('987654321', 'new desk', '', [], 'new note');
    binding.account = 'second';
    final replacement = _Book();
    select(replacement);
    pending.complete(true);
    expect(await add, isNotNull);
    expect(replacement.refreshes, 0);
  });

  testWidgets('modern card allows an existing note to be cleared',
      (tester) async {
    final book = _Book()..result = Future.value(true);
    select(book);
    await show(tester, AddressBookPeerCard(peer: book.peers.single));
    await tester.tap(find.byIcon(Icons.more_vert));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Edit note'));
    await tester.pumpAndSettle();
    await tester.enterText(find.byType(TextField), '');
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.notes, ['']);
    expect(find.text('Edit note'), findsNothing);
  });

  testWidgets('note failure preserves the draft for a single retry',
      (tester) async {
    final pending = Completer<bool>();
    final book = _Book()..result = pending.future;
    select(book);
    await openEditor(tester);
    await tester.tap(find.text('OK'));
    await tester.pump();
    await tester.tap(find.text('OK'));
    expect(book.notes, ['draft']);
    pending.complete(false);
    await tester.pumpAndSettle();
    expect(find.text('draft'), findsOneWidget);
    expect(find.text('push_ab_failed_tip'), findsOneWidget);
    await tester.enterText(find.byType(TextField), 'edited');
    book.result = Future.value(true);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.notes, ['draft', 'edited']);
    expect(find.text('Edit note'), findsNothing);
  });

  testWidgets('a read-only change or replacement cannot receive a pending note',
      (tester) async {
    final book = _Book();
    select(book);
    await openEditor(tester);
    book.writable = false;
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(book.notes, isEmpty);
    expect(find.text('draft'), findsOneWidget);
    final replacement = _Book();
    select(replacement);
    await tester.tap(find.text('OK'));
    await tester.pumpAndSettle();
    expect(replacement.notes, isEmpty);
    expect(find.text('draft'), findsOneWidget);
  });

  testWidgets('cancelled note ignores a delayed failure', (tester) async {
    final pending = Completer<bool>();
    select(_Book()..result = pending.future);
    await openEditor(tester);
    await tester.tap(find.text('OK'));
    await tester.pump();
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    pending.complete(false);
    await tester.pumpAndSettle();
    expect(find.text('Edit note'), findsNothing);
    expect(tester.takeException(), isNull);
  });

  testWidgets('a late note response cannot refresh the next account',
      (tester) async {
    final pending = Completer<bool>();
    final book = _Book()..result = pending.future;
    select(book);
    await openEditor(tester);
    await tester.tap(find.text('OK'));
    await tester.pump();
    binding.account = 'second';
    final replacement = _Book();
    select(replacement);
    editAbPeerNoteDialog(id);
    pending.complete(true);
    await tester.pumpAndSettle();
    expect(replacement.refreshes, 0);
    expect(find.text('existing note'), findsOneWidget);
    expect(find.text('Edit note'), findsOneWidget);
  });
}
