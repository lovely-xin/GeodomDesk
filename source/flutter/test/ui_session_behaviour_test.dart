import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/pages/server_page.dart' as desktop;
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/mobile/pages/server_page.dart' as mobile;
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import 'fixtures/client_binding.dart';

class _UiBinding extends ClientBinding {
  (String, String, String)? credentials;
  final voice = <(int, String, bool)>[];

  @override
  Future<bool?> sessionGetRemember(
          {required SessionID sessionId, dynamic hint}) async =>
      false;

  @override
  Future<void> sessionLogin({
    required SessionID sessionId,
    required String osUsername,
    required String osPassword,
    required String password,
    required bool remember,
    dynamic hint,
  }) async {
    credentials = (osUsername, osPassword, password);
  }

  @override
  Future<void> cmHandleIncomingVoiceCall(
      {required int id,
      required String requestId,
      required bool accept,
      dynamic hint}) async {
    voice.add((id, requestId, accept));
  }

  @override
  Future<void> sessionSetViewStyle({
    required SessionID sessionId,
    required String value,
    dynamic hint,
  }) async {}
}

void main() {
  final binding = _UiBinding();
  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  test('a CM draft must not follow a different recipient', () {
    final chat = ChatModel(WeakReference<FFI>(gFFI))..isConnManager = true;
    addTearDown(chat.dispose);
    chat.changeCurrentKey(MessageKey('peer-A', 10));
    chat.textController.text = 'draft for A';
    chat.changeCurrentKey(MessageKey('peer-B', 20));
    expect(chat.currentKey.connId, 20);
    expect(chat.textController.text, isEmpty,
        reason: 'A new recipient must not inherit a pending draft');
  });

  test('live tabs from the same peer retain separate drafts until disconnect',
      () {
    final chat = gFFI.chatModel;
    final first = Client(7, true, false, false, 'QA', 'A', true, false, true);
    final second = Client(8, true, false, false, 'QA', 'A', true, false, true);
    final clients = gFFI.serverModel.clients..addAll([first, second]);
    addTearDown(() {
      clients.clear();
      chat.forgetRecipient(7);
      chat.forgetRecipient(8);
    });
    chat.changeCurrentKey(MessageKey('A', 7));
    chat.textController.value = const TextEditingValue(
        text: 'draft', composing: TextRange(start: 1, end: 3));
    chat.changeCurrentKey(MessageKey('A', 8));
    expect(chat.textController.text, isEmpty);
    chat.textController.text = 'draft two';
    chat.changeCurrentKey(MessageKey('A', 7));
    expect(chat.textController.text, 'draft');
    expect(chat.textController.value.composing.isCollapsed, isTrue);
    chat.forgetRecipient(7);
    chat.changeCurrentKey(MessageKey('A', 7));
    expect(chat.textController.text, isEmpty);
    chat.changeCurrentKey(MessageKey('A', 8));
    expect(chat.textController.text, 'draft two');
  });

  test(
      'password-only mode blocks connection approval but permits authorized voice',
      () async {
    final server = gFFI.serverModel;
    final client =
        Client(12, false, false, false, 'QA', 'B', true, false, true);
    server.clients.add(client);
    addTearDown(() => server.clients.remove(client));
    binding.approveMode = 'password';
    await server.updatePasswordModel();
    expect(server.approveMode, 'password');
    expect(server.sendLoginResponse(client, true), isFalse);
    client.voiceRequestId = 'A';
    expect(server.handleVoiceCall(client, 'A', true), isFalse);
    client.authorized = true;
    expect(server.canAnswerVoiceCall(client), isTrue);
    client.audio = false;
    expect(server.canAnswerVoiceCall(client), isFalse);
    client.audio = true;
    client.disconnected = true;
    expect(server.canAnswerVoiceCall(client), isFalse);
  });

  Future<Client> showInvite(WidgetTester tester,
      {required bool mobileCard}) async {
    final server = gFFI.serverModel;
    final client =
        Client(23, true, false, false, 'QA', '123456789', true, false, true)
          ..voiceRequestId = 'A';
    server.clients.add(client);
    const channel = MethodChannel('window_manager');
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (_) async => true);
    addTearDown(() {
      messenger.setMockMethodCallHandler(channel, null);
      gFFI.dialogManager.dismissAll();
      server.clients.remove(client);
      binding.voice.clear();
    });
    await tester.pumpWidget(MaterialApp(
        navigatorKey: globalKey,
        theme: MyTheme.lightTheme,
        home: Scaffold(
            body: ChangeNotifierProvider.value(
                value: server,
                child: mobileCard
                    ? const mobile.ConnectionManager()
                    : desktop.buildConnectionCard(client)))));
    return client;
  }

  void replaceInvite(Client client) {
    for (final id in [null, 'B']) {
      gFFI.serverModel.updateVoiceCallState({
        'client': jsonEncode({
          ...client.toJson(),
          'incoming_voice_call': id != null,
          'voice_request_id': id,
        }),
      });
    }
  }

  testWidgets('a withdrawn voice dialog and card cannot decide the next call',
      (tester) async {
    final server = gFFI.serverModel;
    final client = await showInvite(tester, mobileCard: true);
    final dismiss = tester
        .widget<TextButton>(find.widgetWithText(TextButton, 'Dismiss'))
        .onPressed!;
    server.showVoiceCallDialog(client);
    await tester.pump();
    final dialog = find.byType(CustomAlertDialog);
    final old = tester.widget<CustomAlertDialog>(dialog);
    replaceInvite(client);
    server.showVoiceCallDialog(client);
    await tester.pump(Duration.zero);
    old.onSubmit!();
    old.onCancel!();
    dismiss();
    expect(binding.voice, isEmpty);
    expect(client.voiceRequestId, 'B');
    final current = tester.widget<CustomAlertDialog>(dialog);
    current.onSubmit!();
    current.onCancel!();
    await tester.pump();
    expect(binding.voice, [(23, 'B', true)]);
    expect(dialog, findsNothing);
    expect(find.text('Accept'), findsNothing);
  });

  testWidgets('desktop clicks stay bound to the displayed voice invitation',
      (tester) async {
    final client = await showInvite(tester, mobileCard: false);
    await tester.tap(find.text('Accept'));
    await tester.pump();
    expect(binding.clickChecks, greaterThan(0));
    final held =
        await tester.startGesture(tester.getCenter(find.text('Dismiss')));
    replaceInvite(client);
    await tester.pump(Duration.zero);
    await held.up();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 150));
    expect(binding.voice, isEmpty);
    await tester.tap(find.text('Dismiss'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 150));
    expect(binding.voice, [(23, 'B', false)]);
    await tester.pumpWidget(const SizedBox.shrink());
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  test('an invitation without an identifier cannot be answered', () {
    final server = gFFI.serverModel;
    final data = Client(24, true, false, false, 'QA', 'B', true, false, true)
        .toJson()
      ..['incoming_voice_call'] = true;
    final client = Client.fromJson(data);
    server.clients.add(client);
    addTearDown(() => server.clients.remove(client));
    expect(server.canAnswerVoiceCall(client), isFalse);
    expect(server.handleVoiceCall(client, '', false), isFalse);
    expect(binding.voice, isEmpty);
  });

  testWidgets('connection passwords preserve leading and trailing spaces',
      (tester) async {
    await tester.pumpWidget(
        MaterialApp(navigatorKey: globalKey, home: const Scaffold()));
    enterUserLoginAndPasswordDialog(gFFI.sessionId, gFFI.dialogManager, 'QA');
    await tester.pump();
    await tester.pump();
    final fields = find.byType(TextField);
    expect(fields, findsNWidgets(3));
    await tester.enterText(fields.at(0), ' QA ');
    await tester.enterText(fields.at(1), ' pass　');
    await tester.enterText(fields.at(2), '  ');
    tester
        .widget<CustomAlertDialog>(find.byType(CustomAlertDialog))
        .onSubmit!();
    expect(binding.credentials, ('QA', ' pass　', '  '));
    gFFI.dialogManager.dismissAll();
    await tester.pumpAndSettle();
  });

  testWidgets('reset restores the selected custom scale at 200% DPI',
      (tester) async {
    final canvas = CanvasModel(WeakReference<FFI>(gFFI));
    addTearDown(canvas.dispose);
    canvas.setDesktopViewport(const Size(800, 600), 2);
    canvas.applyViewStyle(kRemoteViewStyleCustom,
        customScale: 1.25, refreshMousePos: false, userInitiated: true);
    final expected = canvas.scale;
    expect(expected, closeTo(.625, 1e-6));
    canvas.update(20, 40, 1.7);
    canvas.reset();
    await tester.pump();
    expect(canvas.scale, closeTo(expected, 1e-6));
  });

  testWidgets('Shift+Tab traverses back in a shared dialog', (tester) async {
    final nodes = List.generate(3, (_) => FocusNode());
    for (final node in nodes) {
      addTearDown(node.dispose);
    }
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: CustomAlertDialog(
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [for (final node in nodes) TextField(focusNode: node)],
      ),
    ))));
    await tester.pump();
    nodes[1].requestFocus();
    await tester.pump();
    expect(nodes[1].hasPrimaryFocus, isTrue);
    await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
    await tester.pump();
    expect(nodes[0].hasPrimaryFocus, isTrue);
  });

  testWidgets('Enter submits after Tab and lets an IME commit first',
      (tester) async {
    final text = TextEditingController();
    addTearDown(text.dispose);
    int submitted = 0;
    await tester.pumpWidget(MaterialApp(
        home: Scaffold(
            body: CustomAlertDialog(
      onSubmit: () => submitted++,
      content: Column(mainAxisSize: MainAxisSize.min, children: [
        const TextField(autofocus: true),
        TextField(controller: text),
      ]),
    ))));
    await tester.pump();
    await tester.sendKeyEvent(LogicalKeyboardKey.tab);
    await tester.pump();
    text.value = const TextEditingValue(
        text: 'ni', composing: TextRange(start: 0, end: 2));
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(submitted, 0);
    text.text = '你';
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    expect(submitted, 1);
  });

  testWidgets('cancel in the old approval dialog never closes a new tab',
      (tester) async {
    final removed = <String>[];
    final tabs = DesktopTabController(
      tabType: DesktopTabType.remoteScreen,
      onRemoved: (index, key) => removed.add(key),
    );
    Get.put<DesktopTabController>(tabs);
    addTearDown(() async {
      gFFI.dialogManager.dismissAll();
      tabs.clear();
      await Get.delete<DesktopTabController>();
      tabs.state.value.pageController.dispose();
    });
    final oldId = gFFI.id;
    gFFI.id = 'A';
    addTearDown(() => gFFI.id = oldId);
    for (final id in ['A', 'B']) {
      tabs.add(TabInfo(key: id, label: id, page: Center(child: Text(id))),
          select: false);
    }
    await tester.pumpWidget(MaterialApp(
      navigatorKey: globalKey,
      home: Scaffold(
          body: PageView(
        controller: tabs.state.value.pageController,
        children: tabs.state.value.tabs.map((tab) => tab.page).toList(),
      )),
    ));
    await tester.pump(const Duration(milliseconds: 150));
    showWaitAcceptDialog(gFFI.sessionId, 'wait-remote-accept-nook', 'Prompt',
        'Waiting for A', gFFI.dialogManager);
    await tester.pump();
    await tester.pump();
    expect(find.text('Cancel'), findsOneWidget);
    tabs.jumpToByKey('B');
    await tester.pump(const Duration(milliseconds: 50));
    expect(tabs.state.value.selectedTabInfo.key, 'B');
    expect(tabs.state.value.pageController.page, 1);
    if (find.text('Cancel').evaluate().isNotEmpty) {
      await tester.tap(find.text('Cancel'));
      await tester.pump();
    }
    gFFI.dialogManager.dismissAll();
    await tester.pump(const Duration(milliseconds: 200));
    await tester.pumpWidget(const SizedBox.shrink());
    expect(removed, isNot(contains('B')),
        reason: 'Old approval must be bound to A or ignored');
  });
}
