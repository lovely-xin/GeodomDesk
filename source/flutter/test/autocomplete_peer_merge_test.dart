import 'package:flutter_hbb/common/widgets/autocomplete.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_test/flutter_test.dart';

Peer _peer({
  required String id,
  String alias = '',
  String username = '',
  String hostname = '',
  bool online = false,
}) {
  final peer = Peer(
    id: id,
    username: username,
    hostname: hostname,
    alias: alias,
    platform: '',
    tags: [],
    hash: '',
    password: '',
    forceAlwaysRelay: false,
    rdpPort: '',
    rdpUsername: '',
    loginName: '',
    device_group_name: '',
    note: '',
  );
  peer.online = online;
  return peer;
}

void main() {
  test('a late preview cannot collapse a refreshed list or undo a logout', () {
    final order = RecentPageOrder();
    bool accept(int id, {bool preview = false, bool populated = false}) =>
        order.accepts({
          'recentRequest': '$id',
          if (preview) 'preview': '1',
        }, populated: populated);

    expect(accept(1, preview: true), isTrue);
    expect(accept(1, populated: true), isTrue);
    expect(accept(2, preview: true, populated: true), isFalse);
    expect(accept(1), isFalse);
    expect(accept(3), isTrue);
    expect(accept(2), isFalse);
    expect(accept(3, preview: true), isFalse);
    expect(order.accepts({}, populated: false), isTrue);
  });

  test('recent pages hide only the local ID, including late results', () {
    final all = [
      _peer(id: '123456781', hostname: 'same'),
      _peer(id: '123456782', hostname: 'same'),
    ];
    for (final self in all) {
      final visible = all.toList();
      final remaining = ['123456783', self.id];
      expect(hideLocalRecentPeer('', visible, remaining), isFalse);
      expect(hideLocalRecentPeer(self.id, visible, remaining), isTrue);
      expect(hideLocalRecentPeer(self.id, visible, remaining), isFalse);
      expect(visible.single.id, isNot(self.id));
      expect(remaining, ['123456783']);
      expect(all.length, 2);
    }
  });

  test('connection suggestions cannot re-add this device from another list', () {
    final self = _peer(id: '123456781', alias: 'Desk', online: true);
    final other = _peer(id: '123456782', alias: 'Desk');
    final saved = [self, other];
    final remote = _peer(id: '123456781@other');
    List<Peer> suggestions(String id) => mergeAutocompletePeers(
          localDeviceId: id,
          addressBookPeers: saved,
          groupPeers: [self, remote],
          lanPeers: [_peer(id: '123 456 781')],
          recentPeers: [self],
          restRecentPeerIds: [self.id, other.id, '123456783'],
        );

    expect(suggestions('').first.id, self.id);
    final filtered = suggestions('123 456 781');
    expect(filtered.map((p) => p.id), [other.id, remote.id, '123456783']);
    expect(autocompleteOnlineQueryIds(filtered, limit: 2), [other.id, remote.id]);
    expect(suggestions(other.id).first.id, self.id);
    expect(saved, [self, other]);
    expect(self.online, isTrue);
  });

  test('search preserves recent order, source data and equal status groups', () {
    final peers = [
      _peer(id: '4', hostname: 'H'),
      _peer(id: '2', alias: 'H', online: true),
      _peer(id: '1', username: 'h', online: true),
      _peer(id: '3')..note = 'H',
    ];
    Iterable<String> ids(PeerTabIndex tab, String sort) =>
        matchPeers(peers, tab, ' h ', sort, null).map((p) => p.id);
    expect(ids(PeerTabIndex.ab, PeerSortType.status), ['2', '1', '4', '3']);
    expect(ids(PeerTabIndex.ab, PeerSortType.remoteId), ['1', '3', '4', '2']);
    expect(ids(PeerTabIndex.recent, PeerSortType.status), ['4', '2', '1']);
    expect(peers.map((p) => p.id), ['4', '2', '1', '3']);
  });

  test('partial status updates are idempotent and keep unqueried peers', () {
    final peers = [
      _peer(id: '1'),
      _peer(id: '1'),
      _peer(id: '2', online: true),
      _peer(id: '3', online: true),
      _peer(id: ''),
    ];
    final batch = peerOnlineUpdates({'onlines': '1,2,1,', 'offlines': '2'});
    expect(applyPeerOnlineUpdates(peers, batch), isTrue);
    expect(peers.map((p) => p.online), [true, true, false, true, false]);
    expect(applyPeerOnlineUpdates(peers, batch), isFalse);
    expect(applyPeerOnlineUpdates(peers, peerOnlineUpdates({})), isFalse);
  });

  test('merged autocomplete peers keep address book metadata and online state',
      () {
    final peers = mergeAutocompletePeers(
      addressBookPeers: [
        _peer(id: '123456789', alias: 'Office PC', username: 'ab-user'),
      ],
      lanPeers: [
        _peer(id: '123456789', username: 'lan-user', online: true),
      ],
    );

    expect(peers, hasLength(1));
    expect(peers.single.id, '123456789');
    expect(peers.single.alias, 'Office PC');
    expect(peers.single.username, 'ab-user');
    expect(peers.single.online, isTrue);
  });

  test('online callback updates currently displayed options', () async {
    final loader = AllPeersLoader(
      queryOnlines: (ids) async {},
      queryOnlineDebounce: Duration(milliseconds: 1),
    );
    final displayedOptions = [_peer(id: '123456789')];

    loader.queryOnlines(displayedOptions);
    loader.updateOnlineStateForTesting({
      'onlines': '123456789',
      'offlines': '',
    });

    expect(displayedOptions.single.online, isTrue);
    await Future.delayed(Duration(milliseconds: 2));
  });
}
