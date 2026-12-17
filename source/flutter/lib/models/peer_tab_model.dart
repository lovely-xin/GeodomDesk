import 'dart:convert';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/peer_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';

import '../common.dart';
import 'model.dart';

enum PeerTabIndex {
  recent,
  fav,
  lan,
  ab,
  group,
}

class PeerTabModel with ChangeNotifier {
  WeakReference<FFI> parent;
  int get currentTab => _currentTab;
  int _currentTab = 0; // index in tabNames
  static const int maxTabCount = 5;
  static const List<String> tabNames = [
    'Recent sessions',
    'Favorites',
    'Discovered',
    'Address book',
    'Accessible devices',
  ];
  static const List<IconData> icons = [
    Icons.access_time_filled,
    Icons.star,
    Icons.explore,
    IconFont.addressBook,
    IconFont.deviceGroupFill,
  ];
  List<bool> isEnabled = List.from([
    true,
    true,
    !isWeb && bind.mainGetLocalOption(key: "disable-discovery-panel") != "Y",
    !(bind.isDisableAb() || bind.isDisableAccount()),
    !(bind.isDisableGroupPanel() || bind.isDisableAccount()),
  ]);
  final List<bool> _isVisible = List.filled(maxTabCount, true, growable: false);
  List<bool> get isVisibleEnabled => () {
        final list = _isVisible.toList();
        for (int i = 0; i < maxTabCount; i++) {
          list[i] = list[i] && isEnabled[i];
        }
        return list;
      }();
  final List<int> orders =
      List.generate(maxTabCount, (index) => index, growable: false);
  List<int> get visibleEnabledOrderedIndexs =>
      orders.where((e) => _isVisible[e] && isEnabled[e]).toList();
  final _selectedPeers = <String, Peer>{};
  int get selectedCount => _selectedPeers.length;
  // Actions can await the backend while the device list is changing.
  List<Peer> get selectedPeers => _selectedPeers.values.toList(growable: false);
  bool _multiSelectionMode = false;
  bool get multiSelectionMode => _multiSelectionMode;
  List<Peer> _currentTabCachedPeers = List.empty(growable: true);
  List<Peer> get currentTabCachedPeers => _currentTabCachedPeers;
  bool _isShiftDown = false;
  bool get isShiftDown => _isShiftDown;
  String _lastId = '';
  String get lastId => _lastId;

  PeerTabModel(this.parent) {
    // visible
    try {
      final option = bind.getLocalFlutterOption(k: kOptionPeerTabVisible);
      if (option.isNotEmpty) {
        List<dynamic> decodeList = jsonDecode(option);
        if (decodeList.length == _isVisible.length) {
          for (int i = 0; i < _isVisible.length; i++) {
            if (decodeList[i] is bool) {
              _isVisible[i] = decodeList[i];
            }
          }
        }
      }
    } catch (e) {
      debugPrint("failed to get peer tab visible list:$e");
    }
    // order
    try {
      final option = bind.getLocalFlutterOption(k: kOptionPeerTabOrder);
      if (option.isNotEmpty) {
        List<dynamic> decodeList = jsonDecode(option);
        if (decodeList.length == maxTabCount) {
          var sortedList = decodeList.toList();
          sortedList.sort();
          bool valid = true;
          for (int i = 0; i < maxTabCount; i++) {
            if (sortedList[i] is! int || sortedList[i] != i) {
              valid = false;
            }
          }
          if (valid) {
            for (int i = 0; i < orders.length; i++) {
              orders[i] = decodeList[i];
            }
          }
        }
      }
    } catch (e) {
      debugPrint("failed to get peer tab order list: $e");
    }
    // init currentTab
    _currentTab =
        int.tryParse(bind.getLocalFlutterOption(k: kOptionPeerTabIndex)) ?? 0;
    if (_currentTab < 0 || _currentTab >= maxTabCount) {
      _currentTab = 0;
    }
    _trySetCurrentTabToFirstVisibleEnabled();
  }

  void setCurrentTab(int index) {
    if (_currentTab == index || !visibleEnabledOrderedIndexs.contains(index)) {
      return;
    }
    _currentTab = index;
    _resetSelection();
    _currentTabCachedPeers = const [];
    notifyListeners();
  }

  String tabTooltip(int index) {
    if (index >= 0 && index < tabNames.length) {
      return translate(tabNames[index]);
    }
    return index.toString();
  }

  IconData tabIcon(int index) {
    if (index >= 0 && index < icons.length) {
      return icons[index];
    }
    return Icons.help;
  }

  void _resetSelection() {
    _multiSelectionMode = false;
    _selectedPeers.clear();
    _lastId = '';
  }

  void setMultiSelectionMode(bool mode) {
    if (_multiSelectionMode == mode) return;
    if (mode) {
      _multiSelectionMode = true;
    } else {
      _resetSelection();
    }
    notifyListeners();
  }

  select(Peer peer) {
    if (!_multiSelectionMode) {
      // https://github.com/flutter/flutter/issues/101275#issuecomment-1604541700
      // After onTap, the shift key should be pressed for a while when not in multiselection mode,
      // because onTap is delayed when onDoubleTap is not null
      if (isDesktop || isWebDesktop) return;
      _multiSelectionMode = true;
    }
    final first = _isShiftDown && _lastId.isNotEmpty
        ? _currentTabCachedPeers.indexWhere((p) => p.id == _lastId)
        : -1;
    final last = first < 0
        ? -1
        : _currentTabCachedPeers.indexWhere((p) => p.id == peer.id);
    if (last >= 0) {
      final remove = isPeerSelected(peer.id);
      for (var i = min(first, last); i <= max(first, last); i++) {
        final item = _currentTabCachedPeers[i];
        if (remove) {
          _selectedPeers.remove(item.id);
        } else {
          _selectedPeers[item.id] = item;
        }
      }
    } else if (_selectedPeers.remove(peer.id) == null) {
      _selectedPeers[peer.id] = peer;
    }
    _lastId = peer.id;
    notifyListeners();
  }

  // The list is supplied during build. Publish only changes used by the toolbar.
  void setCurrentTabCachedPeers(List<Peer> peers) {
    var changed = _currentTabCachedPeers.isEmpty != peers.isEmpty;
    _currentTabCachedPeers = peers;
    if (_selectedPeers.isNotEmpty) {
      final visible = {for (final peer in peers) peer.id: peer};
      final previous = selectedCount;
      _selectedPeers.removeWhere((id, _) => !visible.containsKey(id));
      _selectedPeers.updateAll((id, _) => visible[id]!);
      if (!visible.containsKey(_lastId)) _lastId = '';
      changed |= previous != selectedCount;
    }
    if (changed) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (hasListeners) notifyListeners();
      });
    }
  }

  void selectAll() {
    for (final peer in _currentTabCachedPeers) {
      _selectedPeers[peer.id] = peer;
    }
    notifyListeners();
  }

  bool isPeerSelected(String id) => _selectedPeers.containsKey(id);

  // Never apply a confirmation to a new or partially filtered set of devices.
  bool stillSelected(List<Peer> peers) =>
      multiSelectionMode &&
      peers.isNotEmpty &&
      peers.length == selectedCount &&
      peers.every((p) => isPeerSelected(p.id));

  setShiftDown(bool v) {
    if (_isShiftDown != v) {
      _isShiftDown = v;
      if (_multiSelectionMode) {
        notifyListeners();
      }
    }
  }

  setTabVisible(int index, bool visible) {
    if (index >= 0 && index < maxTabCount) {
      if (_isVisible[index] != visible) {
        final previous = _currentTab;
        _isVisible[index] = visible;
        if (index == _currentTab && !visible) {
          _trySetCurrentTabToFirstVisibleEnabled();
        } else if (visible && visibleEnabledOrderedIndexs.length == 1) {
          _currentTab = index;
        }
        if (previous != _currentTab || visibleEnabledOrderedIndexs.isEmpty) {
          _resetSelection();
          _currentTabCachedPeers = const [];
        }
        try {
          bind.setLocalFlutterOption(
              k: kOptionPeerTabVisible, v: jsonEncode(_isVisible));
        } catch (_) {}
        notifyListeners();
      }
    }
  }

  _trySetCurrentTabToFirstVisibleEnabled() {
    if (!visibleEnabledOrderedIndexs.contains(_currentTab)) {
      if (visibleEnabledOrderedIndexs.isNotEmpty) {
        _currentTab = visibleEnabledOrderedIndexs.first;
      }
    }
  }

  reorder(int oldIndex, int newIndex) {
    if (oldIndex < newIndex) {
      newIndex -= 1;
    }
    final visible = visibleEnabledOrderedIndexs;
    if (oldIndex == newIndex || oldIndex < 0 || oldIndex >= visible.length ||
        newIndex < 0 || newIndex >= visible.length) return;
    final oldTabValue = visible[oldIndex];
    final newTabValue = visible[newIndex];
    int oldValueIndex = orders.indexOf(oldTabValue);
    int newValueIndex = orders.indexOf(newTabValue);
    final list = orders.toList();
    if (oldIndex != -1 && newIndex != -1) {
      list.removeAt(oldValueIndex);
      list.insert(newValueIndex, oldTabValue);
      for (int i = 0; i < list.length; i++) {
        orders[i] = list[i];
      }
      bind.setLocalFlutterOption(k: kOptionPeerTabOrder, v: jsonEncode(orders));
      notifyListeners();
    }
  }
}
