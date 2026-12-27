import 'dart:async';
import 'dart:collection';

import 'package:flutter_hbb/common/formatter/id_formatter.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';
import 'package:visibility_detector/visibility_detector.dart';
import 'package:window_manager/window_manager.dart';

import '../../common.dart';
import '../../models/peer_model.dart';
import '../../models/platform_model.dart';
import 'peer_card.dart';

typedef PeerFilter = bool Function(Peer peer);
typedef PeerCardBuilder = Widget Function(Peer peer);

class PeerSortType {
  static const String remoteId = 'Remote ID';
  static const String remoteHost = 'Remote Host';
  static const String username = 'Username';
  static const String status = 'Status';

  static const values = [remoteId, remoteHost, username, status];
}

class LoadEvent {
  static const String recent = 'load_recent_peers';
  static const String favorite = 'load_fav_peers';
  static const String lan = 'load_lan_peers';
  static const String addressBook = 'load_address_book_peers';
  static const String group = 'load_group_peers';
}

class PeersModelName {
  static const String recent = 'recent peer';
  static const String favorite = 'fav peer';
  static const String lan = 'discovered peer';
  static const String addressBook = 'address book peer';
  static const String group = 'group peer';
}

/// for peer search text, global obs value
final peerSearchText = "".obs;

final peerSort = _readPeerSort().obs;

String _readPeerSort() {
  final saved = bind.getLocalFlutterOption(k: kOptionPeerSorting);
  return PeerSortType.values.contains(saved) ? saved : PeerSortType.remoteId;
}

final peerSearchTextController =
    TextEditingController(text: peerSearchText.value);

void clearPeerSearch() {
  peerSearchTextController.clear();
  peerSearchText.value = '';
}

class _PeersView extends StatefulWidget {
  final Peers peers;
  final PeerFilter? peerFilter;
  final PeerCardBuilder peerCardBuilder;
  final PeerTabIndex peerTabIndex;

  const _PeersView(
      {required this.peers,
      required this.peerCardBuilder,
      required this.peerTabIndex,
      this.peerFilter,
      Key? key})
      : super(key: key);

  @override
  _PeersViewState createState() => _PeersViewState();
}

/// State for the peer widget.
class _PeersViewState extends State<_PeersView>
    with WindowListener, WidgetsBindingObserver {
  static const int _maxQueryCount = 3;
  final HashMap<String, String> _emptyMessages = HashMap.from({
    LoadEvent.recent: 'empty_recent_tip',
    LoadEvent.favorite: 'empty_favorite_tip',
    LoadEvent.lan: 'empty_lan_tip',
    LoadEvent.addressBook: 'empty_address_book_tip',
  });
  final space = (isDesktop || isWebDesktop) ? 12.0 : 8.0;
  final _curPeers = <String>{};
  Set<String>? _statusPeers;
  Timer? _onlineTimer;
  var _lastWindowRestoreTime = DateTime.now();
  var _queryCount = 0;
  bool _isActive = true;
  bool? _publicServer;

  final _scrollController = ScrollController();
  String _lastQuery = '';

  @override
  void initState() {
    super.initState();
    windowManager.addListener(this);
    WidgetsBinding.instance.addObserver(this);
    switch (widget.peerTabIndex) {
      case PeerTabIndex.recent:
        bind.mainLoadRecentPeers();
        break;
      case PeerTabIndex.fav:
        bind.mainLoadFavPeers();
        break;
      case PeerTabIndex.lan:
        bind.mainLoadLanPeers();
        bind.mainDiscover();
        break;
      case PeerTabIndex.ab:
      case PeerTabIndex.group:
        break;
    }
    bind.mainIsUsingPublicServer().then((value) {
      if (!mounted) return;
      _publicServer = value;
      _scheduleOnlineCheck();
    });
  }

  @override
  void dispose() {
    windowManager.removeListener(this);
    WidgetsBinding.instance.removeObserver(this);
    _onlineTimer?.cancel();
    _scrollController.dispose();
    super.dispose();
  }

  @override
  void onWindowFocus() {
    if (!_isActive || _queryCount >= _maxQueryCount) {
      _isActive = true;
      _scheduleOnlineCheck();
    }
  }

  @override
  void onWindowBlur() {
    // We need this comparison because window restore (on Windows) also triggers `onWindowBlur()`.
    // Maybe it's a bug of the window manager, but the source code seems to be correct.
    //
    // Although `onWindowRestore()` is called after `onWindowBlur()` in my test,
    // we need the following comparison to ensure that `_isActive` is true in the end.
    if (isWindows &&
        DateTime.now().difference(_lastWindowRestoreTime) <
            const Duration(milliseconds: 300)) {
      return;
    }
    _isActive = false;
    _onlineTimer?.cancel();
  }

  @override
  void onWindowRestore() {
    // Window restore (on MacOS and Linux) also triggers `onWindowFocus()`.
    // But on Windows, it triggers `onWindowBlur()`, maybe it's a bug of the window manager.
    if (!isWindows) return;
    onWindowFocus();
    _lastWindowRestoreTime = DateTime.now();
  }

  @override
  void onWindowMinimize() {
    _isActive = false;
    _onlineTimer?.cancel();
  }

  // This function is required for mobile.
  // `onWindowFocus` works fine for desktop.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    super.didChangeAppLifecycleState(state);
    if (isDesktop || isWebDesktop) return;
    if (state == AppLifecycleState.resumed) {
      onWindowFocus();
    } else {
      _isActive = false;
      _onlineTimer?.cancel();
    }
  }

  @override
  Widget build(BuildContext context) {
    // We should avoid too many rebuilds. MacOS(m1, 14.6.1) on Flutter 3.19.6.
    // Continuous rebuilds of `ChangeNotifierProvider` will cause memory leak.
    // Simple demo can reproduce this issue.
    return ChangeNotifierProvider<Peers>.value(
      value: widget.peers,
      child: Consumer<Peers>(builder: (context, peers, child) {
        if (peers.peers.isEmpty) {
          _curPeers.clear();
          _statusPeers = null;
          _onlineTimer?.cancel();
          gFFI.peerTabModel.setCurrentTabCachedPeers([]);
          return Center(
            child: SingleChildScrollView(
              primary: false,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  Icon(
                    Icons.sentiment_very_dissatisfied_rounded,
                    color: Theme.of(context).tabBarTheme.labelColor,
                    size: 40,
                  ).paddingOnly(bottom: 10),
                  Text(
                    translate(
                      _emptyMessages[widget.peers.loadEvent] ?? 'Empty',
                    ),
                    textAlign: TextAlign.center,
                    style: TextStyle(
                      color: Theme.of(context).tabBarTheme.labelColor,
                    ),
                  ),
                ],
              ),
            ),
          );
        } else {
          return _buildPeersView(peers);
        }
      }),
    );
  }

  void onVisibilityChanged(VisibilityInfo info) {
    if (!mounted) return;
    final key = (info.key as ValueKey<String>).value;
    if (!key.startsWith(widget.peers.name)) return;
    final id = key.substring(widget.peers.name.length);
    final changed = info.visibleFraction > 0.00001
        ? _curPeers.add(id)
        : _curPeers.remove(id);
    if (changed && _statusPeers == null) _scheduleOnlineCheck();
  }

  String _cardId(String id) => widget.peers.name + id;

  Widget _buildPeersView(Peers model) {
    return Obx(() {
      final sortedBy =
          widget.peerTabIndex == PeerTabIndex.recent ? null : peerSort.value;
      final query = peerSearchText.value;
      if (_lastQuery != query) {
        _lastQuery = query;
        // Only a new query moves the viewport. Status polling and sync must
        // preserve the user's place in long lists.
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted || _lastQuery != query) return;
          for (final position in _scrollController.positions) {
            if (position.hasPixels && position.pixels != 0) position.jumpTo(0);
          }
        });
      }
      final peers = matchPeers(
        model.peers,
        widget.peerTabIndex,
        query,
        sortedBy,
        widget.peerFilter,
      );
      // Status sort needs off-screen entries too. Other views poll just the
      // visible cards and coalesce the callbacks from a scroll or resize.
      final all = sortedBy == PeerSortType.status
          ? peers.map((p) => p.id).toSet()
          : null;
      if (!setEquals(_statusPeers, all)) {
        _statusPeers = all;
        _scheduleOnlineCheck();
      }
      gFFI.peerTabModel.setCurrentTabCachedPeers(peers);
      Widget card(BuildContext context, int index) {
        final peer = peers[index];
        return VisibilityDetector(
          key: ValueKey(_cardId(peer.id)),
          onVisibilityChanged: onVisibilityChanged,
          child: widget.peerCardBuilder(peer),
        );
      }

      if (peers.isEmpty) {
        _curPeers.clear();
        _onlineTimer?.cancel();
        return Center(
          child: SingleChildScrollView(
            primary: false,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.search_off_rounded,
                  size: 32, color: Theme.of(context).hintColor),
              const SizedBox(height: 8),
              Text(translate('Empty')),
              if (peerSearchText.isNotEmpty)
                TextButton(
                  onPressed: clearPeerSearch,
                  child: Text(translate('Clear')),
                ),
            ]),
          ),
        );
      }
      return Obx(() {
        final portrait = stateGlobal.isPortrait.isTrue;
        final view = peerCardUiType.value;
        if (portrait || view == PeerUiType.list) {
          return ListView.builder(
            controller: _scrollController,
            padding: EdgeInsetsDirectional.only(end: portrait ? 0 : space),
            itemCount: peers.length,
            itemExtent: portrait ? null : peerTileHeight(context) + space,
            itemBuilder: (context, index) => Padding(
              padding: EdgeInsets.only(bottom: space),
              child: card(context, index),
            ),
          );
        }
        return PeerGrid(
          controller: _scrollController,
          compact: view == PeerUiType.tile,
          spacing: space,
          itemCount: peers.length,
          itemBuilder: card,
        );
      });
    });
  }

  void _scheduleOnlineCheck() {
    _onlineTimer?.cancel();
    _queryCount = 0;
    if (_publicServer == null ||
        !_isActive ||
        (_statusPeers ?? _curPeers).isEmpty) {
      return;
    }
    _onlineTimer = Timer(const Duration(milliseconds: 200), _queryOnlines);
  }

  void _queryOnlines() {
    final ids = _statusPeers ?? _curPeers;
    if (!mounted || !_isActive || ids.isEmpty) return;
    final hidden = isWeb && !stateGlobal.isWebVisible ||
        (isWeb || isAndroid || isIOS) && !stateGlobal.isInMainPage;
    if (!hidden) {
      unawaited(bind
          .queryOnlines(ids: ids.toList(growable: false))
          .catchError((Object error) {
        debugPrint('Peer status query failed: ${error.runtimeType}');
      }));
      if (_publicServer == true) {
        _queryCount++;
        if (_queryCount >= _maxQueryCount) return;
      }
    }
    _onlineTimer =
        Timer(Duration(seconds: _publicServer == true ? 20 : 6), _queryOnlines);
  }
}

double peerTileHeight(BuildContext context) =>
    56 + _textHeightExtra(context, 2);

double _textHeightExtra(BuildContext context, int lines) {
  final scaled = MediaQuery.textScalerOf(context).scale(14);
  return (scaled - 14).clamp(0.0, double.infinity) * 1.35 * lines;
}

// Fixed extents let the viewport skip offscreen cards during scroll and resize.
class PeerGrid extends StatelessWidget {
  const PeerGrid({
    super.key,
    this.controller,
    required this.compact,
    required this.spacing,
    required this.itemCount,
    required this.itemBuilder,
  });

  final ScrollController? controller;
  final bool compact;
  final double spacing;
  final int itemCount;
  final IndexedWidgetBuilder itemBuilder;

  @override
  Widget build(BuildContext context) {
    final extent = compact
        ? peerTileHeight(context)
        : 116.0 + _textHeightExtra(context, 4);
    return LayoutBuilder(builder: (context, constraints) {
      final minWidth = compact ? 210.0 : 224.0;
      final columns = (constraints.maxWidth / (minWidth + spacing)).floor();
      return GridView.builder(
        controller: controller,
        primary: false,
        padding: EdgeInsetsDirectional.only(end: spacing, bottom: spacing),
        gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(
          crossAxisCount: columns < 1 ? 1 : columns,
          mainAxisExtent: extent,
          mainAxisSpacing: spacing,
          crossAxisSpacing: spacing,
        ),
        itemCount: itemCount,
        itemBuilder: itemBuilder,
      );
    });
  }
}

List<Peer> matchPeers(List<Peer> source, PeerTabIndex tab, String search,
    String? sortedBy, PeerFilter? filter) {
  final query = peerSearchQuery(search);
  final matches = source.where((p) =>
      (filter == null || filter(p)) &&
      (query.isEmpty || matchPeer(query, p, tab)));
  // Keep every match selectable. Cards are built lazily and the native
  // presence client already splits large status queries into wire batches.
  if (tab == PeerTabIndex.recent) {
    return matches.toList(growable: false);
  }

  // Sort a filtered copy, never the address book or its observable list.
  final peers = matches.toList();
  switch (sortedBy) {
    case PeerSortType.status:
      return peers
          .where((p) => p.online)
          .followedBy(peers.where((p) => !p.online))
          .toList(growable: false);
    case PeerSortType.remoteHost:
      peers.sort((a, b) =>
          a.hostname.toLowerCase().compareTo(b.hostname.toLowerCase()));
      break;
    case PeerSortType.username:
      peers.sort((a, b) =>
          a.username.toLowerCase().compareTo(b.username.toLowerCase()));
      break;
    default:
      peers.sort((a, b) => a.getId().compareTo(b.getId()));
  }
  return peers;
}

abstract class BasePeersView extends StatelessWidget {
  final PeerTabIndex peerTabIndex;
  final PeerFilter? peerFilter;
  final PeerCardBuilder peerCardBuilder;

  const BasePeersView({
    Key? key,
    required this.peerTabIndex,
    this.peerFilter,
    required this.peerCardBuilder,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    Peers peers;
    switch (peerTabIndex) {
      case PeerTabIndex.recent:
        peers = gFFI.recentPeersModel;
        break;
      case PeerTabIndex.fav:
        peers = gFFI.favoritePeersModel;
        break;
      case PeerTabIndex.lan:
        peers = gFFI.lanPeersModel;
        break;
      case PeerTabIndex.ab:
        peers = gFFI.abModel.peersModel;
        break;
      case PeerTabIndex.group:
        peers = gFFI.groupModel.peersModel;
        break;
    }
    return _PeersView(
        key: ValueKey(peerTabIndex),
        peers: peers,
        peerFilter: peerFilter,
        peerCardBuilder: peerCardBuilder,
        peerTabIndex: peerTabIndex);
  }
}

class RecentPeersView extends BasePeersView {
  RecentPeersView(
      {Key? key, EdgeInsets? menuPadding, ScrollController? scrollController})
      : super(
          key: key,
          peerTabIndex: PeerTabIndex.recent,
          peerCardBuilder: (Peer peer) => RecentPeerCard(
            peer: peer,
            menuPadding: menuPadding,
          ),
        );
}

class FavoritePeersView extends BasePeersView {
  FavoritePeersView(
      {Key? key, EdgeInsets? menuPadding, ScrollController? scrollController})
      : super(
          key: key,
          peerTabIndex: PeerTabIndex.fav,
          peerCardBuilder: (Peer peer) => FavoritePeerCard(
            peer: peer,
            menuPadding: menuPadding,
          ),
        );
}

class DiscoveredPeersView extends BasePeersView {
  DiscoveredPeersView(
      {Key? key, EdgeInsets? menuPadding, ScrollController? scrollController})
      : super(
          key: key,
          peerTabIndex: PeerTabIndex.lan,
          peerCardBuilder: (Peer peer) => DiscoveredPeerCard(
            peer: peer,
            menuPadding: menuPadding,
          ),
        );
}

class AddressBookPeersView extends BasePeersView {
  AddressBookPeersView(
      {Key? key, EdgeInsets? menuPadding, ScrollController? scrollController})
      : super(
          key: key,
          peerTabIndex: PeerTabIndex.ab,
          peerFilter: (Peer peer) =>
              _hitTag(gFFI.abModel.selectedTags, peer.tags),
          peerCardBuilder: (Peer peer) => AddressBookPeerCard(
            peer: peer,
            menuPadding: menuPadding,
          ),
        );

  static bool _hitTag(List<dynamic> selectedTags, List<dynamic> idents) {
    if (selectedTags.isEmpty) {
      return true;
    }
    // The result of a no-tag union with normal tags, still allows normal tags to perform union or intersection operations.
    final selectedNormalTags =
        selectedTags.where((tag) => tag != kUntagged).toList();
    if (selectedTags.contains(kUntagged)) {
      if (idents.isEmpty) return true;
      if (selectedNormalTags.isEmpty) return false;
    }
    if (gFFI.abModel.filterByIntersection.value) {
      for (final tag in selectedNormalTags) {
        if (!idents.contains(tag)) {
          return false;
        }
      }
      return true;
    } else {
      for (final tag in selectedNormalTags) {
        if (idents.contains(tag)) {
          return true;
        }
      }
      return false;
    }
  }
}

class MyGroupPeerView extends BasePeersView {
  MyGroupPeerView(
      {Key? key, EdgeInsets? menuPadding, ScrollController? scrollController})
      : super(
          key: key,
          peerTabIndex: PeerTabIndex.group,
          peerFilter: filter,
          peerCardBuilder: (Peer peer) => MyGroupPeerCard(
            peer: peer,
            menuPadding: menuPadding,
          ),
        );

  static bool filter(Peer peer) {
    final model = gFFI.groupModel;
    if (model.searchAccessibleItemNameText.isNotEmpty) {
      final text = model.searchAccessibleItemNameText.value.toLowerCase();
      final searchPeersOfUser = model.users.any((user) =>
          user.name == peer.loginName &&
          (user.name.toLowerCase().contains(text) ||
              user.displayNameOrName.toLowerCase().contains(text)));
      final searchPeersOfDeviceGroup =
          peer.device_group_name.toLowerCase().contains(text) &&
              model.deviceGroups.any((g) => g.name == peer.device_group_name);
      if (!searchPeersOfUser && !searchPeersOfDeviceGroup) {
        return false;
      }
    }
    if (model.selectedAccessibleItemName.isNotEmpty) {
      if (model.isSelectedDeviceGroup.value) {
        if (model.selectedAccessibleItemName.value != peer.device_group_name) {
          return false;
        }
      } else {
        if (model.selectedAccessibleItemName.value != peer.loginName) {
          return false;
        }
      }
    }
    return true;
  }
}
