import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fixtures/client_binding.dart';

void main() {
  final binding = ClientBinding();

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  test('concurrent tabs share account and device state, never input or frames',
      () {
    final first = FFI(null);
    final other = FFI(null);
    for (final tab in [first, other]) {
      expect(tab.serverModel, same(gFFI.serverModel));
      expect(tab.userModel, same(gFFI.userModel));
      expect(tab.abModel, same(gFFI.abModel));
      expect(tab.recentPeersModel, same(gFFI.recentPeersModel));
      expect(tab.peerTabModel, same(gFFI.peerTabModel));
    }
    expect(first.inputModel, isNot(same(other.inputModel)));
    expect(first.imageModel, isNot(same(other.imageModel)));
    expect(first.fileModel, isNot(same(other.fileModel)));
    expect(first.chatModel, isNot(same(other.chatModel)));
  });

  testWidgets('filtered or newly switched lists invalidate pending actions',
      (tester) async {
    final model = gFFI.peerTabModel;
    final peers = List.generate(1000, (i) => Peer.fromJson({'id': '${i + 1}'}));
    model.setCurrentTabCachedPeers(peers);
    model.setMultiSelectionMode(true);
    model.select(peers.last);
    model.setShiftDown(true);
    model.select(peers.first);
    expect(model.selectedCount, peers.length);
    final pending = model.selectedPeers;
    expect(model.stillSelected(pending), isTrue);
    model.setCurrentTabCachedPeers(peers.sublist(4));
    expect(model.stillSelected(pending), isFalse);
    expect(model.selectedCount, 996);
    model.setShiftDown(false);
    model.setCurrentTab(1);
    expect(model.selectedCount, 0);
    expect(model.multiSelectionMode, isFalse);
    expect(model.currentTabCachedPeers, isEmpty);
    await tester.pump();
  });

  test('a password refresh does not leave an old value available for copy',
      () async {
    final model = gFFI.serverModel;
    binding.approveMode = 'password';
    binding.temporaryPassword = 'fixture';
    binding.deviceId = '100000001';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isTrue);
    expect(model.canCopyPassword, isTrue);
    binding.temporaryPassword = '';
    binding.deviceId = '';
    await model.fetchID();
    await model.updatePasswordModel();
    expect(model.canCopyId, isFalse);
    expect(model.canCopyPassword, isFalse);
    expect(model.serverPasswd.text, isNot('fixture'));
  });

  test('listeners can be removed or replaced while dispatch awaits', () async {
    const event = 'fixture-event';
    final seen = <String>[];
    platformFFI.registerEventHandler(event, 'first', (_) async {
      seen.add('first');
      await Future<void>.value();
      platformFFI.unregisterEventHandler(event, 'first');
      platformFFI.unregisterEventHandler(event, 'removed');
      platformFFI.registerEventHandler(event, 'next', (_) async {
        seen.add('new');
      }, replace: true);
    });
    platformFFI.registerEventHandler(event, 'removed', (_) async {
      seen.add('removed');
    });
    platformFFI.registerEventHandler(event, 'next', (_) async {
      seen.add('old');
    });
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first']);
    await platformFFI.tryHandle({'name': event});
    expect(seen, ['first', 'new']);
    platformFFI.unregisterEventHandler(event, 'next');
  });
}
