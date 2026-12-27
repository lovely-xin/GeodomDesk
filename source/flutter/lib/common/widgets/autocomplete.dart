import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/formatter/id_formatter.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/common/widgets/peer_card.dart';

@visibleForTesting
List<Peer> mergeAutocompletePeers({
  String localDeviceId = '',
  Iterable<Peer> addressBookPeers = const [],
  Iterable<Peer> groupPeers = const [],
  Iterable<Peer> lanPeers = const [],
  Iterable<Peer> recentPeers = const [],
  Iterable<String> restRecentPeerIds = const [],
}) {
  final combinedPeers = <String, Peer>{};
  final local = trimID(localDeviceId);
  // A saved address or LAN entry can reintroduce a hidden recent device.
  // Compare the numeric ID only, preserving aliases and server-qualified IDs.
  bool skip(String id) =>
      id.isEmpty ||
      id == local ||
      (local.isNotEmpty && id.length > local.length && trimID(id) == local);

  void addPeer(Peer peer) {
    if (skip(peer.id)) {
      return;
    }
    final existingPeer = combinedPeers[peer.id];
    if (existingPeer == null) {
      combinedPeers[peer.id] = Peer.copy(peer);
    } else if (peer.online) {
      existingPeer.online = true;
    }
  }

  for (final peer in addressBookPeers) {
    addPeer(peer);
  }
  for (final peer in groupPeers) {
    addPeer(peer);
  }
  for (final peer in lanPeers) {
    addPeer(peer);
  }
  for (final peer in recentPeers) {
    addPeer(peer);
  }
  for (final id in restRecentPeerIds) {
    if (!skip(id) && !combinedPeers.containsKey(id)) {
      combinedPeers[id] = Peer.fromJson({'id': id});
    }
  }

  return combinedPeers.values.toList(growable: false);
}

@visibleForTesting
List<String> autocompleteOnlineQueryIds(
  Iterable<Peer> options, {
  required int limit,
}) {
  if (limit <= 0) return const [];
  final ids = <String>[];
  final seenIds = <String>{};
  for (final peer in options) {
    if (peer.id.isEmpty || seenIds.contains(peer.id)) {
      continue;
    }
    seenIds.add(peer.id);
    ids.add(peer.id);
    if (ids.length >= limit) {
      break;
    }
  }
  return ids;
}

class AllPeersLoader extends ChangeNotifier {
  List<Peer> _peers = const [];
  List<Peer> _options = const [];
  bool _focused = false;
  bool _disposed = false;
  String _filter = '';
  Set<String> _lastQueryOnlineIds = {};
  DateTime _lastQueryOnlineTime = DateTime.fromMillisecondsSinceEpoch(0);
  Timer? _queryOnlineTimer;
  final Future<void> Function(List<String> ids) _queryOnlines;
  final Duration _queryOnlineDebounce;

  static int _nextListenerId = 0;
  final String _listenerKey = 'AllPeersLoader${_nextListenerId++}';
  bool _listening = false;
  static const String _cbQueryOnlines = 'callback_query_onlines';
  static const Duration _queryOnlineInterval = Duration(seconds: 5);
  static const int _maxQueryOnlineOptions = 20;

  AllPeersLoader({
    @visibleForTesting Future<void> Function(List<String> ids)? queryOnlines,
    @visibleForTesting Duration? queryOnlineDebounce,
  })  : _queryOnlines = queryOnlines ?? ((ids) => bind.queryOnlines(ids: ids)),
        _queryOnlineDebounce =
            queryOnlineDebounce ?? const Duration(milliseconds: 300);

  void init() {
    if (_listening || _disposed) return;
    _listening = true;
    gFFI.recentPeersModel.addListener(_recentChanged);
    gFFI.lanPeersModel.addListener(_lanChanged);
    gFFI.abModel.addPeerUpdateListener(_listenerKey, _mergeAllPeers);
    gFFI.groupModel.addPeerUpdateListener(_listenerKey, _mergeAllPeers);
    platformFFI.registerEventHandler(
        _cbQueryOnlines, _listenerKey, (evt) async => _updateOnlineState(evt));
  }

  @override
  void dispose() {
    if (_listening) {
      gFFI.recentPeersModel.removeListener(_recentChanged);
      gFFI.lanPeersModel.removeListener(_lanChanged);
      gFFI.abModel.removePeerUpdateListener(_listenerKey);
      gFFI.groupModel.removePeerUpdateListener(_listenerKey);
      platformFFI.unregisterEventHandler(_cbQueryOnlines, _listenerKey);
    }
    _queryOnlineTimer?.cancel();
    _disposed = true;
    super.dispose();
  }

  void setFocused(bool focused, String text) {
    _focused = focused;
    _filter = peerSearchQuery(text);
    if (!focused) {
      _queryOnlineTimer?.cancel();
      _peers = const [];
      _options = const [];
      return;
    }
    if (gFFI.recentPeersModel.peers.isEmpty) bind.mainLoadRecentPeers();
    if (gFFI.lanPeersModel.peers.isEmpty) bind.mainLoadLanPeers();
    _mergeAllPeers();
  }

  // On a cold start peers can arrive after the field value. Keep the overlay
  // mounted until then, without displaying or selecting a placeholder.
  Iterable<Peer> optionsFor(TextEditingValue value) {
    final filter = peerSearchQuery(value.text);
    if (_filter != filter) {
      _filter = filter;
      if (_focused) _filterPeers();
    }
    if (_filter.isNotEmpty && _options.isEmpty) {
      return [Peer.fromJson(const {})];
    }
    return _options;
  }

  void _filterPeers() {
    queryOnlines(_filter.isEmpty
        ? const []
        : _peers
            .where((p) => matchPeer(_filter, p, PeerTabIndex.recent))
            .toList(growable: false));
  }

  void _recentChanged() {
    if (gFFI.recentPeersModel.event == UpdateEvent.load) _mergeAllPeers();
  }

  void _lanChanged() {
    if (gFFI.lanPeersModel.event == UpdateEvent.load) _mergeAllPeers();
  }

  void _mergeAllPeers() {
    if (_disposed || !_focused) return;
    _peers = mergeAutocompletePeers(
      localDeviceId: gFFI.recentPeersModel.localDeviceId,
      addressBookPeers: gFFI.abModel.allPeers(),
      groupPeers: gFFI.groupModel.peers,
      lanPeers: gFFI.lanPeersModel.peers,
      recentPeers: gFFI.recentPeersModel.peers,
      restRecentPeerIds: gFFI.recentPeersModel.restPeerIds,
    );
    _filterPeers();
    notifyListeners();
  }

  void _updateOnlineState(Map<String, dynamic> evt) {
    if (_disposed || (_peers.isEmpty && _options.isEmpty)) return;
    final updates = peerOnlineUpdates(evt);
    // Update displayed objects first so unrelated batches never rebuild the UI.
    final changed = applyPeerOnlineUpdates(_options, updates);
    applyPeerOnlineUpdates(_peers, updates);
    if (changed) notifyListeners();
  }

  void queryOnlines(List<Peer> options) {
    if (_disposed) return;
    _options = options;
    _queryOnlineTimer?.cancel();
    final ids = autocompleteOnlineQueryIds(
      options,
      limit: _maxQueryOnlineOptions,
    ).toSet();
    if (ids.isEmpty ||
        (setEquals(ids, _lastQueryOnlineIds) &&
            DateTime.now().difference(_lastQueryOnlineTime) <
                _queryOnlineInterval)) {
      return;
    }
    _queryOnlineTimer = Timer(_queryOnlineDebounce, () async {
      _lastQueryOnlineIds = ids;
      _lastQueryOnlineTime = DateTime.now();
      try {
        await _queryOnlines(ids.toList(growable: false));
      } catch (e) {
        if (identical(_lastQueryOnlineIds, ids)) _lastQueryOnlineIds = {};
        debugPrint('query autocomplete online state failed: $e');
      }
    });
  }

  @visibleForTesting
  void updateOnlineStateForTesting(Map<String, dynamic> evt) {
    _updateOnlineState(evt);
  }
}

// The input and the connect actions share one value. Delayed history loads
// must never replace a pasted ID, an IME composition, or an intentional clear.
class RemoteIdController extends IDTextEditingController {
  final focusNode = FocusNode();
  final loader = AllPeersLoader();
  final _highlight = ValueNotifier<String?>(null);
  final _optionsScroll = ScrollController();
  String _lastInput = '';

  void _inputChanged() {
    if (_lastInput == text) return;
    _lastInput = text;
    _highlight.value = null;
    if (_optionsScroll.hasClients && _optionsScroll.offset != 0) {
      _optionsScroll.jumpTo(0);
    }
  }

  // Async matches can differ from the snapshot cached by RawAutocomplete.
  // Only accept a row explicitly highlighted by the operator, by stable ID.
  bool selectHighlighted() {
    if (!value.composing.isCollapsed) return true;
    final selected = _highlight.value;
    if (selected == null) return false;
    _highlight.value = null;
    if (loader._options.any((peer) => peer.id == selected)) {
      id = selected;
      focusNode.unfocus();
    }
    return true;
  }

  KeyEventResult _handleKey(FocusNode node, KeyEvent event) {
    if (event is KeyUpEvent || !value.composing.isCollapsed) return KeyEventResult.ignored;
    final key = event.logicalKey;
    final options = loader._options;
    if (key == LogicalKeyboardKey.escape && options.isNotEmpty) {
      _highlight.value = null;
      focusNode.unfocus();
      return KeyEventResult.handled;
    }
    if ((key == LogicalKeyboardKey.enter || key == LogicalKeyboardKey.numpadEnter) &&
        selectHighlighted()) return KeyEventResult.handled;
    final down = key == LogicalKeyboardKey.arrowDown;
    if (options.isEmpty || !down && key != LogicalKeyboardKey.arrowUp) {
      return KeyEventResult.ignored;
    }
    final old = options.indexWhere((peer) => peer.id == _highlight.value);
    final next = old < 0
        ? (down ? 0 : options.length - 1)
        : (old + (down ? 1 : -1)).clamp(0, options.length - 1);
    _highlight.value = options[next].id;
    if (_optionsScroll.hasClients) {
      final position = _optionsScroll.position;
      final row = (position.maxScrollExtent + position.viewportDimension - 5) /
          options.length;
      final top = next * row;
      final bottom = top + row + 5;
      if (position.pixels > top) {
        _optionsScroll.jumpTo(top);
      } else if (position.pixels + position.viewportDimension < bottom) {
        _optionsScroll.jumpTo(bottom - position.viewportDimension);
      }
    }
    return KeyEventResult.handled;
  }
  bool _interacted = false;
  bool _disposed = false;

  void init() {
    loader.init();
    addListener(_inputChanged);
    focusNode.addListener(_focusChanged);
    WidgetsBinding.instance.addPostFrameCallback((_) async {
      if (_disposed || _interacted || text.isNotEmpty) return;
      try {
        final lastId = await bind.mainGetLastRemoteId();
        if (!_disposed && !_interacted && text.isEmpty && lastId.isNotEmpty) {
          id = lastId;
        }
      } catch (error) {
        debugPrint('Could not load last remote ID: ${error.runtimeType}');
      }
    });
  }

  void _focusChanged() {
    if (focusNode.hasFocus) _interacted = true;
    _highlight.value = null;
    loader.setFocused(focusNode.hasFocus, text);
    if (focusNode.hasFocus && value.composing.isCollapsed) {
      selection = TextSelection(baseOffset: 0, extentOffset: text.length);
    }
  }

  @override
  void dispose() {
    _disposed = true;
    focusNode.removeListener(_focusChanged);
    focusNode.dispose();
    loader.dispose();
    _highlight.dispose();
    _optionsScroll.dispose();
    super.dispose();
  }
}

class RemoteIdAutocomplete extends StatelessWidget {
  const RemoteIdAutocomplete({
    super.key,
    required this.controller,
    required this.fieldViewBuilder,
  });

  final RemoteIdController controller;
  final AutocompleteFieldViewBuilder fieldViewBuilder;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(builder: (context, constraints) {
      return RawAutocomplete<Peer>(
        focusNode: controller.focusNode,
        textEditingController: controller,
        optionsBuilder: controller.loader.optionsFor,
        displayStringForOption: (peer) =>
            peer.id.isEmpty ? controller.text : idForEditing(peer.id),
        fieldViewBuilder: (context, text, focus, submit) => Focus(
          canRequestFocus: false,
          onKeyEvent: controller._handleKey,
          child: fieldViewBuilder(context, text, focus, submit),
        ),
        onSelected: (peer) {
          if (peer.id.isNotEmpty) controller.focusNode.unfocus();
        },
        optionsViewBuilder: (context, select, _) => ListenableBuilder(
          listenable: Listenable.merge([
            controller.loader, controller, controller._highlight,
          ]),
          builder: (context, _) {
            final matches = controller.loader._options;
            if (matches.isEmpty) return const SizedBox.shrink();
            final rowHeight = 47.0 +
                (MediaQuery.textScalerOf(context).scale(14) - 14)
                        .clamp(0.0, double.infinity) *
                    2.6;
            return Align(
              alignment: AlignmentDirectional.topStart,
              child: SizedBox(
                width: constraints.maxWidth,
                height: rowHeight * matches.length.clamp(1, 4) + 5,
                child: Material(
                  elevation: 4,
                  borderRadius: BorderRadius.circular(10),
                  clipBehavior: Clip.antiAlias,
                  child: ListView.builder(
                    primary: false,
                    controller: controller._optionsScroll,
                    itemExtent: rowHeight,
                    itemCount: matches.length,
                    padding: const EdgeInsets.only(top: 5),
                    itemBuilder: (context, index) {
                      final peer = matches[index];
                      final active = controller._highlight.value == peer.id;
                      return Semantics(
                        selected: active,
                        child: Ink(
                          decoration: active
                              ? BoxDecoration(
                                  color: MyTheme.accent.withOpacity(.14),
                                  border: const BorderDirectional(
                                    start: BorderSide(color: MyTheme.accent, width: 3),
                                  ),
                                )
                              : null,
                          child: AutocompletePeerTile(
                            onSelect: () => select(peer),
                            peer: peer,
                          ),
                        ),
                      );
                    },
                  ),
                ),
              ),
            );
          },
        ),
      );
    });
  }
}

class AutocompletePeerTile extends StatelessWidget {
  const AutocompletePeerTile({
    super.key,
    required this.onSelect,
    required this.peer,
  });

  final VoidCallback onSelect;
  final Peer peer;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final name = [
      if (bind.mainGetBuildinOption(key: kHideUsernameOnCard) != 'Y')
        peer.username,
      peer.hostname,
    ].where((s) => s.isNotEmpty).join('@');
    final id = formatID(peer.id);
    final subtitle = peer.alias.isEmpty
        ? name
        : [id, name].where((s) => s.isNotEmpty).join(' · ');
    final colors = peer.tags
        .take(5)
        .map((tag) => gFFI.abModel.getCurrentAbTagColor(tag))
        .toList();
    return Tooltip(
      message: (isDesktop || isWebDesktop) && peer.tags.isNotEmpty
          ? '${translate('Tags')}: ${peer.tags.join(', ')}'
          : '',
      child: Padding(
        padding: const EdgeInsets.fromLTRB(5, 0, 5, 5),
        child: InkWell(
          onTap: onSelect,
          borderRadius: BorderRadius.circular(6),
          child: Row(children: [
            Container(
              width: 38,
              height: 38,
              alignment: Alignment.center,
              decoration: BoxDecoration(
                color: str2color('${peer.id}${peer.platform}', 0xcc),
                borderRadius: BorderRadius.circular(7),
              ),
              child: peer.platform.isEmpty
                  ? const Icon(Icons.computer, color: Colors.white, size: 22)
                  : getPlatformImage(peer.platform, size: 24),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisAlignment: MainAxisAlignment.center,
                children: [
                  Row(children: [
                    getOnline(6, peer.online),
                    Expanded(
                      child: Text(peer.alias.isEmpty ? id : peer.alias,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: theme.textTheme.titleSmall
                              ?.copyWith(height: 1.2)),
                    ),
                  ]),
                  if (subtitle.isNotEmpty)
                    Text(subtitle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: theme.textTheme.bodySmall?.copyWith(
                            height: 1.2,
                            color:
                                theme.colorScheme.onSurface.withOpacity(.72))),
                ],
              ),
            ),
            if (colors.isNotEmpty)
              SizedBox(
                width: 26,
                child: Align(
                  alignment: Alignment.centerRight,
                  child: CustomPaint(
                      painter: TagPainter(radius: 3, colors: colors)),
                ),
              ),
            const SizedBox(width: 6),
          ]),
        ),
      ),
    );
  }
}
