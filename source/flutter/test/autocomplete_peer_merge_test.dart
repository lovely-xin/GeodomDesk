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
