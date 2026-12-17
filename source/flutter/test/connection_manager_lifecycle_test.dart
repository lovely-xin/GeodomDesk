import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/desktop/pages/server_page.dart';
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';

import 'fixtures/client_binding.dart';
import 'fixtures/ui_preview.dart';

Client terminal(int id) =>
    Client(id, false, false, false, '设备运维 QA', '100000001', true, false, false)
      ..isTerminal = true;

void main() {
  test('read the complete connection list before replacing any tabs', () {
    final data = terminal(1).toJson();
    expect(decodeClientSnapshot(jsonEncode([data])).single.isTerminal, isTrue);
    expect(() => decodeClientSnapshot(jsonEncode([data, data])),
        throwsFormatException);
    expect(() => decodeClientSnapshot(jsonEncode([data, null])),
        throwsA(isA<TypeError>()));
    expect(decodeClientSnapshot('[]'), isEmpty);
  });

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

    binding.lastRemoteClick = DateTime.now().millisecondsSinceEpoch.toDouble();
    await tester.tap(find.text(translate('Cancel')));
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
    model.jumpTo(3);
    final replacement = terminal(3)..peerId = '100000099';
    model.addConnection({'client': jsonEncode(replacement)});
    expect(model.clients, hasLength(2));
    expect(model.clients.last.peerId, replacement.peerId);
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
    expect(model.isSelectedClient(model.clients[1]), isTrue);

    await tester.pumpWidget(const SizedBox.shrink());
    final reads = binding.snapshotRequests;
    model.dispose();
    await tester.pump(const Duration(seconds: 1));
    expect(binding.snapshotRequests, reads);
    expect(tester.takeException(), isNull);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
