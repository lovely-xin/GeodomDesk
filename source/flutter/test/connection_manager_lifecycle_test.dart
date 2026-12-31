import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/desktop/pages/server_page.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart'
    show DesktopTab, TabInfo;
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_hbb/utils/platform_channel.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';
import 'package:window_manager/window_manager.dart' show WindowListener;

import 'fixtures/client_binding.dart';
import 'fixtures/ui_preview.dart';

class _CloseBinding extends ClientBinding {
  int preferenceWrites = 0;
  int mouseMessages = 0;

  @override
  void sessionEnqueueMouse(
      {required SessionID sessionId, required String msg, dynamic hint}) {
    mouseMessages++;
  }

  @override
  bool isCustomClient({dynamic hint}) => false;

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    preferenceWrites++;
  }
}

Client terminal(int id) =>
    Client(id, false, false, false, '设备运维 QA', '100000001', true, false, false)
      ..isTerminal = true;

void main() {
  testWidgets('approval can use the normal window if native focus fails',
      (tester) async {
    const host = MethodChannel('org.rustdesk.rustdesk/host');
    final messenger = tester.binding.defaultBinaryMessenger;
    final present = RdPlatformChannel.instance.presentConnectionManager;
    addTearDown(() => messenger.setMockMethodCallHandler(host, null));

    messenger.setMockMethodCallHandler(host, (_) async {
      throw MissingPluginException();
    });
    expect(await present(), isFalse);
    messenger.setMockMethodCallHandler(host, (_) async {
      throw PlatformException(code: 'failed');
    });
    expect(await present(), isFalse);
    final reply = Completer<bool>();
    messenger.setMockMethodCallHandler(host, (_) => reply.future);
    final pending = present();
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 1001));
    expect(await pending, isFalse);
    reply.complete(true);
    await tester.pump();
    messenger.setMockMethodCallHandler(host, (_) async => true);
    expect(await present(), isTrue);
  });

  test('read the complete connection list before replacing any tabs', () {
    final data = terminal(1).toJson();
    expect(decodeClientSnapshot(jsonEncode([data])).single.isTerminal, isTrue);
    expect(() => decodeClientSnapshot(jsonEncode([data, data])),
        throwsFormatException);
    expect(() => decodeClientSnapshot(jsonEncode([data, null])),
        throwsA(isA<TypeError>()));
    expect(decodeClientSnapshot('[]'), isEmpty);
  });

  test('mobile approval and card labels distinguish each session type', () {
    final client = terminal(1);
    expect(client.connectionLabel, 'Terminal');
    client.isTerminal = false;
    expect(client.connectionLabel, 'Share screen');
    client.portForward = 'localhost:1234';
    expect(client.connectionLabel, 'TCP tunneling');
    client.portForward = '';
    client.isViewCamera = true;
    expect(client.connectionLabel, 'View camera');
    client.isViewCamera = false;
    client.isFileTransfer = true;
    expect(client.connectionLabel, 'Transfer file');
  });

  testWidgets('closing the manager confirms once before hiding or disconnecting',
      (tester) async {
    isTest = true;
    final oldDesktopType = desktopType;
    final binding = _CloseBinding();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    desktopType = DesktopType.cm;

    var inputCleanups = 0;
    gFFI.inputModel.onRelativeMouseModeDisabled = () => inputCleanups++;
    final model = gFFI.serverModel;
    const channel = MethodChannel('window_manager');
    final calls = <String>[];
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (call) async {
      calls.add(call.method);
      return call.method == 'isPreventClose';
    });
    addTearDown(() {
      messenger.setMockMethodCallHandler(channel, null);
      desktopType = oldDesktopType;
      return tester.binding.setSurfaceSize(null);
    });
    for (final id in [1, 2]) {
      model.clients.add(terminal(id));
      model.tabController.add(TabInfo(
          key: '$id', label: 'QA $id', closable: false, page: const SizedBox()));
    }
    await tester.binding.setSurfaceSize(const Size(300, 490));
    await tester.pumpWidget(MaterialApp(
        navigatorKey: globalKey,
        theme: MyTheme.lightTheme,
        home: const DesktopServerPage()));
    await tester.pump(const Duration(milliseconds: 550));
    final tab = find.byType(DesktopTab);
    final close = tester.widget<DesktopTab>(tab).onWindowCloseButton!;
    Future<void> renderDialog() async {
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 350));
    }

    final first = close();
    (tester.state(tab) as WindowListener).onWindowClose();
    expect(await close(), isFalse);
    await renderDialog();
    expect(find.text('Disconnect all devices?'), findsOneWidget);
    await tester.sendKeyEvent(LogicalKeyboardKey.escape);
    await renderDialog();
    expect(find.text('Disconnect all devices?'), findsNothing);
    expect(await first, isFalse);
    expect(binding.disconnected, isEmpty);
    expect(binding.preferenceWrites, 0);
    expect(inputCleanups, 0);
    expect(binding.mouseMessages, 0);
    expect(model.clients, hasLength(2));
    expect(calls, isNot(contains('hide')));
    expect(calls, isNot(contains('close')));

    final second = close();
    await renderDialog();
    await tester.tap(find.text('OK'));
    await renderDialog();
    expect(find.text('Disconnect all devices?'), findsNothing);
    expect(await second, isFalse, reason: 'no second native close');
    expect(binding.disconnected, [1, 2]);
    expect(binding.preferenceWrites, 1);
    expect(inputCleanups, 1);
    expect(binding.mouseMessages, 0);
    expect(calls.where((method) => method == 'close'), hasLength(1));
    await tester.pumpWidget(const SizedBox.shrink());
    model.dispose();
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets('chat and automatic authorization respect the active approval',
      (tester) async {
    isTest = true;
    final oldDesktopType = desktopType;
    final binding = ClientBinding();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    desktopType = DesktopType.cm;
    final model = gFFI.serverModel;
    final chat = gFFI.chatModel..isConnManager = true;
    addTearDown(() => desktopType = oldDesktopType);
    void add(Client client) =>
        model.addConnection({'client': jsonEncode(client)});
    final sender =
        Client(1, true, false, false, 'QA', '100000002', true, false, false);
    add(sender);
    add(terminal(2));
    add(terminal(3));
    model.jumpTo(1);
    add(terminal(3)..authorized = true);
    expect(model.selectedClient?.id, 1, reason: 'keep a manually selected tab');

    add(terminal(4));
    model.jumpTo(4);
    add(terminal(4)..authorized = true);
    expect(model.selectedClient?.id, 2,
        reason: 'continue with the next request');

    add(terminal(5));
    model.jumpTo(5);
    binding.pendingSnapshot = Completer<String?>()
      ..complete(
          jsonEncode([sender, terminal(2), terminal(5)..authorized = true]));
    model.startPolling();
    await tester.pump();
    expect(model.selectedClient?.id, 2,
        reason: 'a snapshot can also finish approval');

    final pending = model.selectedClient!;
    chat.changeCurrentKey(MessageKey(pending.peerId, pending.id));
    await chat.receive(sender.id, 'hello');
    expect(model.isSelectedClient(pending), isTrue);
    expect(chat.currentKey.connId, pending.id);
    expect(chat.isShowCMSidePage, isFalse);
    expect(model.clients.first.unreadChatMessageCount.value, 1);
    final received = chat.messages[MessageKey(sender.peerId, sender.id)];
    expect(received?.chatMessages.single.text, 'hello');
    model.dispose();
    await tester.pump(const Duration(milliseconds: 150));
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));

  testWidgets(
      'approval, cancellation and disconnect target the displayed session',
      (tester) async {
    isTest = true;
    final oldDesktopType = desktopType;
    final binding = ClientBinding()
      ..approveMode = 'password'
      ..pendingSnapshot = Completer<String?>();
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
    await preparePreviews(tester, binding);
    desktopType = DesktopType.cm;
    final model = gFFI.serverModel;
    addTearDown(() {
      desktopType = oldDesktopType;
      return tester.binding.setSurfaceSize(null);
    });

    Future<void> show(Client client,
        {bool dark = false, double scale = 1, double? height}) async {
      await renderFixture(
          tester,
          ChangeNotifierProvider.value(
            value: model,
            child: buildConnectionCard(client),
          ),
          Size(300, height ?? model.closedManagerSize.height - 32),
          dark ? MyTheme.darkTheme : MyTheme.lightTheme,
          scale: scale);
    }

    model.startPolling();
    model.startPolling();
    await tester.pump();
    await tester.pump(const Duration(seconds: 2));
    expect(binding.snapshotRequests, 1, reason: 'only one active read');
    model.addConnection({'client': jsonEncode(terminal(1))});
    expect(model.clients, hasLength(1));
    final cancelled = model.clients.single;
    expect(model.closedManagerSize, const Size(300, 284));
    await show(cancelled);
    expect(find.text(translate('Accept')), findsNothing);
    expect(find.text(translate('Cancel')), findsOneWidget);
    model.sendLoginResponse(cancelled, true);
    expect(binding.responses, isEmpty);
    binding.pendingSnapshot!.complete('[]');
    binding.pendingSnapshot = null;
    binding.approveMode = 'click';
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 501));
    await tester.pump();
    expect(binding.snapshotRequests, 2);
    expect(model.clients.single, same(cancelled),
        reason: 'ignore a delayed snapshot');
    expect(find.text(translate('Accept')), findsOneWidget);
    await captureFixture(tester, 'terminal-approval');

    Future<void> finishClick() async {
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 140));
      await tester.pump();
    }

    await tester.tap(find.text(translate('Cancel')));
    // The remote signal arrives while the native check is outstanding.
    // Rendering and hit testing of a preview can itself exceed 120 ms.
    binding.lastRemoteClick = DateTime.now().millisecondsSinceEpoch.toDouble();
    await finishClick();
    expect(binding.clickChecks, 1);
    expect(binding.disconnected, isEmpty);
    binding.lastRemoteClick = 0;
    await tester.tap(find.text(translate('Cancel')));
    await tester.tap(find.text(translate('Accept')));
    await finishClick();
    expect(binding.disconnected, [1]);
    expect(model.sendLoginResponse(cancelled, true), isFalse);
    expect(binding.responses, isEmpty);
    expect(find.text(translate('Accept')), findsNothing);
    model.onClientRemove({'id': '1', 'close': 'true'});
    model.addConnection({'client': jsonEncode(terminal(1))});
    final first = model.clients.single;
    expect(first, isNot(same(cancelled)));
    await show(first);
    await tester.tap(find.text(translate('Accept')));
    model.addConnection({'client': jsonEncode(terminal(2))});
    model.jumpTo(2);
    await finishClick();
    expect(binding.responses, isEmpty,
        reason: 'selection changed during the click');
    final second = model.clients.last;
    expect(second.id, 2);
    await show(second, dark: true, scale: 1.4);
    expect(find.text('#2'), findsOneWidget);
    await captureFixture(tester, 'terminal-approval-dark');
    await tester.tap(find.text(translate('Accept')));
    await finishClick();
    expect(binding.responses, [(2, true)]);
    expect(second.authorized, isTrue);
    expect(model.isSelectedClient(first), isTrue,
        reason: 'another approval is still waiting');
    model.jumpTo(2);
    await show(second);
    expect(find.text(translate('Disconnect')), findsOneWidget);
    await captureFixture(tester, 'terminal-connected');

    final chat = gFFI.chatModel..isConnManager = true;
    chat.changeCurrentKey(MessageKey(second.peerId, second.id));
    chat.textController.text = 'draft';
    chat.updateConnIdOfKey(MessageKey(first.peerId, first.id));
    expect(chat.currentKey.connId, second.id);
    var sent = 0;
    chat.checkSend(() => sent++);
    model.jumpTo(first.id);
    await finishClick();
    expect(sent, 0, reason: 'a delayed chat cannot follow a tab switch');
    model.jumpTo(second.id);
    chat.checkSend(() => sent++);
    chat.textController.text = 'revised draft';
    await finishClick();
    expect(sent, 0);
    chat.checkSend(() => sent++);
    await finishClick();
    expect(sent, 1);
    await tester.tap(find.text(translate('Disconnect')));
    await finishClick();
    expect(binding.disconnected, [1, 2]);
    expect(first.authorized, isFalse);

    model.onClientRemove({'id': '2', 'close': 'true'});
    await tester.pump(const Duration(milliseconds: 150));
    expect(model.clients.single, same(first));
    model.sendLoginResponse(second, true);
    expect(binding.responses, [(2, true)]);
    final remote = terminal(3)..isTerminal = false;
    model.addConnection({'client': jsonEncode(remote)});
    expect(model.closedManagerSize.height, 490);
    await show(model.clients.last, dark: true, height: 392);
    await captureFixture(tester, 'remote-permissions-dark');

    final pending = model.clients.last;
    void recordTransfer(int id, {bool done = false}) {
      gFFI.cmFileModel.onFileTransferLog({
        'transfer': jsonEncode({
          'connId': id,
          'id': 7,
          'dataSource': 'sample.txt',
          'totalSize': 5,
          'finishedSize': 5,
          'done': done,
        })
      });
    }

    recordTransfer(3);
    expect(first.fileTransfers, isEmpty);
    expect(pending.fileTransfers.single.display(), translate('Transfer file'));
    recordTransfer(3, done: true);
    expect(pending.fileTransfers.single.display(), translate('Finished'));
    void remove(String path, {bool dir = false, String? error}) {
      gFFI.cmFileModel.onFileTransferLog({
        'remove': jsonEncode({
          'connId': pending.id,
          'path': path,
          'dir': dir,
          if (error != null) 'error': error,
        }),
      });
    }

    remove('folder/first');
    remove('folder/block', error: 'Permission denied');
    remove('folder', dir: true, error: 'Not empty');
    expect(pending.fileTransfers, hasLength(4));
    expect(pending.fileTransfers.last.display(), translate('Error'));
    remove('folder', dir: true);
    expect(pending.fileTransfers.map((job) => job.fileName),
        ['sample.txt', 'folder/block', 'folder', 'folder']);
    expect(pending.fileTransfers[1].err, 'Permission denied');
    expect(pending.fileTransfers.last.display(), translate('Finished'));
    model.jumpTo(3);
    final replacement = terminal(3)..peerId = '100000099';
    model.addConnection({'client': jsonEncode(replacement)});
    expect(model.clients, hasLength(2));
    expect(model.clients.last.peerId, replacement.peerId);
    expect(model.clients.last.fileTransfers, isEmpty,
        reason:
            'a reused connection ID must not expose the previous transfer list');
    recordTransfer(3);
    expect(model.sendLoginResponse(pending, true), isFalse);
    expect(binding.responses, [(2, true)]);

    final retained = model.clients.last;
    retained.unreadChatMessageCount.value = 7;
    final incoming = [replacement, first, terminal(4)];
    binding.pendingSnapshot = Completer<String?>()
      ..complete(jsonEncode(incoming));
    await tester.pump(const Duration(milliseconds: 550));
    await tester.pump();
    binding.pendingSnapshot = null;
    expect(model.clients.map((c) => c.id), [1, 3, 4]);
    expect(model.clients[1].unreadChatMessageCount.value, 7);
    expect(model.clients[1].fileTransfers.single.fileName, 'sample.txt');
    expect(model.isSelectedClient(model.clients[1]), isTrue);

    await tester.pumpWidget(const SizedBox.shrink());
    final reads = binding.snapshotRequests;
    model.dispose();
    await tester.pump(const Duration(seconds: 1));
    expect(binding.snapshotRequests, reads);
    expect(tester.takeException(), isNull);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
