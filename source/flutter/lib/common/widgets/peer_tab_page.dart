import 'dart:async';
import 'dart:math' show max;
import 'dart:ui' as ui;

import 'package:bot_toast/bot_toast.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/widgets/address_book.dart';
import 'package:flutter_hbb/common/widgets/dialog.dart';
import 'package:flutter_hbb/common/widgets/my_group.dart';
import 'package:flutter_hbb/common/widgets/peers_view.dart';
import 'package:flutter_hbb/common/widgets/peer_card.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/popup_menu.dart';
import 'package:flutter_hbb/desktop/widgets/material_mod_popup_menu.dart'
    as mod_menu;
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/models/ab_model.dart';
import 'package:flutter_hbb/models/peer_model.dart';

import 'package:flutter_hbb/models/peer_tab_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_svg/flutter_svg.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';
import 'package:pull_down_button/pull_down_button.dart';
import 'package:url_launcher/url_launcher_string.dart';

import '../../common.dart';
import '../../models/platform_model.dart';

class PeerTabPage extends StatefulWidget {
  const PeerTabPage({Key? key}) : super(key: key);
  @override
  State<PeerTabPage> createState() => _PeerTabPageState();
}

class _TabEntry {
  final Widget widget;
  final Function({dynamic hint})? load;
  _TabEntry(this.widget, [this.load]);
}

EdgeInsets? _menuPadding() {
  return (isDesktop || isWebDesktop) ? kDesktopMenuPadding : null;
}

class _PeerTabPageState extends State<PeerTabPage> {
  final List<_TabEntry> entries = [
    _TabEntry(
        RecentPeersView(
          menuPadding: _menuPadding(),
        ),
        ({dynamic hint}) =>
            gFFI.abModel.recentDevices.schedule(force: hint == null)),
    _TabEntry(FavoritePeersView(
      menuPadding: _menuPadding(),
    )),
    _TabEntry(DiscoveredPeersView(
      menuPadding: _menuPadding(),
    )),
    _TabEntry(
        AddressBook(
          menuPadding: _menuPadding(),
        ),
        ({dynamic hint}) => gFFI.abModel.pullAb(
            force: hint == null ? ForcePullAb.listAndCurrent : null,
            quiet: false)),
    _TabEntry(
      MyGroup(
        menuPadding: _menuPadding(),
      ),
      ({dynamic hint}) => gFFI.groupModel.pull(force: hint == null),
    ),
  ];
  RelativeRect? mobileTabContextMenuPos;

  final isOptVisiableFixed = isOptionFixed(kOptionPeerTabVisible);

  _PeerTabPageState() {
    _loadLocalOptions();
  }

  void _loadLocalOptions() {
    final uiType = bind.getLocalFlutterOption(k: kOptionPeerCardUiType);
    final index = int.tryParse(uiType);
    if (index != null && index >= 0 && index < PeerUiType.values.length) {
      peerCardUiType.value = PeerUiType.values[index];
    }
    hideAbTagsPanel.value =
        bind.mainGetLocalOption(key: kOptionHideAbTagsPanel) == 'Y';
  }

  Future<void> handleTabSelection(int tabIndex) async {
    if (tabIndex >= 0 && tabIndex < entries.length) {
      gFFI.peerTabModel.setCurrentTab(tabIndex);
      entries[tabIndex].load?.call(hint: false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final model = Provider.of<PeerTabModel>(context);
    return LayoutBuilder(builder: (context, bounds) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Obx(() {
            final portrait = stateGlobal.isPortrait.isTrue;
            final android = MyTheme.usesAndroidControls(context);
            final height = android
                ? bounds.maxHeight
                    .clamp(0.0, kMinInteractiveDimension)
                    .toDouble()
                : portrait
                    ? 36.0
                    : 40.0;
            final end = portrait ? 2.0 : 12.0;
            var split = false;
            Widget toolbar;
            if (model.multiSelectionMode) {
              toolbar = createMultiSelectionBar(model);
            } else {
              final width = bounds.maxWidth - end;
              final tabs =
                  visibleContextMenuListener(_createSwitchBar(context));
              final controls = portrait
                  ? _portraitRightActions(context)
                  : _landscapeRightActions(context, width);
              if (android) {
                // Keep the row count stable when filtering hides Select.
                final slots = model.visibleEnabledOrderedIndexs.length +
                    controls.length +
                    (model.currentTabCachedPeers.isEmpty ? 1 : 0);
                split = bounds.maxHeight >= 2 * kMinInteractiveDimension &&
                    slots * kMinInteractiveDimension > width - (portrait ? 2 : 8);
              } else {
                split = !portrait && width < 440;
              }
              // Keep the same search field when the soft keyboard changes the
              // available height. Replacing Row with Column drops its focus.
              toolbar = Flex(
                direction: split ? Axis.vertical : Axis.horizontal,
                crossAxisAlignment: split
                    ? CrossAxisAlignment.stretch
                    : CrossAxisAlignment.center,
                children: [
                  Expanded(child: tabs),
                  ConstrainedBox(
                    constraints: BoxConstraints(
                      maxWidth: split ? double.infinity : max(0.0, width - 54),
                      minHeight: split ? height : 0,
                      maxHeight: height,
                    ),
                    child: SingleChildScrollView(
                      scrollDirection: Axis.horizontal,
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: controls,
                      ),
                    ),
                  ),
                ],
              );
            }
            return SizedBox(
              height: split ? height * 2 : height,
              child: Padding(
                padding: EdgeInsetsDirectional.only(
                    start: portrait ? 2 : 0, end: end),
                child: toolbar,
              ),
            );
          }),
          _createPeersView(),
        ],
      );
    });
  }

  Widget _createSwitchBar(BuildContext context) {
    final model = Provider.of<PeerTabModel>(context);
    final visible = model.visibleEnabledOrderedIndexs;
    if (visible.isEmpty) return const SizedBox.expand();
    final fixed = isOptionFixed(kOptionPeerTabIndex);
    final theme = Theme.of(context);
    final android = MyTheme.usesAndroidControls(context);
    final selectedColor = android
        ? theme.colorScheme.secondary
        : theme.brightness == Brightness.dark
            ? const Color(0xFF8CBEFF)
            : const Color(0xFF0866D6);
    return LayoutBuilder(builder: (context, constraints) {
      final width = constraints.maxWidth / visible.length;
      final labels = !android && (isDesktop || isWebDesktop) && width >= 100;
      return ReorderableListView(
        buildDefaultDragHandles: false,
        onReorder: model.reorder,
        scrollDirection: Axis.horizontal,
        children: List.generate(visible.length, (index) {
          final t = visible[index];
          final selected = model.currentTab == t;
          final title = model.tabTooltip(t);
          final color = selected
              ? selectedColor
              : theme.colorScheme.onSurface.withOpacity(.72);
          return ReorderableDragStartListener(
            key: ValueKey(t),
            index: index,
            child: Semantics(
              selected: selected,
              button: true,
              child: Tooltip(
                preferBelow: false,
                message: title,
                onTriggered: isMobile ? mobileShowTabVisibilityMenu : null,
                child: InkWell(
                  borderRadius: BorderRadius.circular(6),
                  onTap: fixed
                      ? null
                      : () async {
                          await handleTabSelection(t);
                          await bind.setLocalFlutterOption(
                              k: kOptionPeerTabIndex, v: t.toString());
                        },
                  child: Container(
                    width: android
                        ? width.clamp(kMinInteractiveDimension, 72.0).toDouble()
                        : labels
                            ? width.clamp(100, 128).toDouble()
                            : width.clamp(32, 44).toDouble(),
                    alignment: Alignment.center,
                    decoration: BoxDecoration(
                      border: Border(
                          bottom: BorderSide(
                              color: selected ? color : Colors.transparent,
                              width: 2)),
                    ),
                    child: Row(
                        mainAxisAlignment: MainAxisAlignment.center,
                        children: [
                          Icon(model.tabIcon(t),
                              size: android ? 22 : 19, color: color),
                          if (labels) ...[
                            const SizedBox(width: 6),
                            Flexible(
                                child: Text(title,
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                    style: TextStyle(
                                        fontSize: 14,
                                        color: color,
                                        fontWeight: selected
                                            ? FontWeight.w600
                                            : FontWeight.normal))),
                          ],
                        ]),
                  ),
                ),
              ),
            ),
          );
        }),
      );
    });
  }

  Widget _createPeersView() {
    final model = Provider.of<PeerTabModel>(context);
    final visible = model.visibleEnabledOrderedIndexs;
    Widget child;
    if (visible.isEmpty) {
      child = visibleContextMenuListener(const SizedBox.expand());
    } else {
      final tab =
          visible.contains(model.currentTab) ? model.currentTab : visible.first;
      if (tab != model.currentTab) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted &&
              !model.visibleEnabledOrderedIndexs.contains(model.currentTab)) {
            model.setCurrentTab(tab);
          }
        });
      }
      child = entries[tab].widget;
    }
    return Expanded(
        child: child.marginSymmetric(
            vertical: (isDesktop || isWebDesktop) ? 12.0 : 6.0));
  }

  Widget _createRefresh(
      {required PeerTabIndex index, required RxBool loading}) {
    final model = Provider.of<PeerTabModel>(context);
    final textColor = Theme.of(context).textTheme.titleLarge?.color;
    return Offstage(
      offstage: model.currentTab != index.index,
      child: Tooltip(
        message: translate('Refresh'),
        child: RefreshWidget(
            onPressed: () {
              if (gFFI.peerTabModel.currentTab < entries.length) {
                entries[gFFI.peerTabModel.currentTab].load?.call();
              }
            },
            spinning: loading,
            child: RotatedBox(
                quarterTurns: 2,
                child: Icon(
                  Icons.refresh,
                  size: 18,
                  color: textColor,
                ))),
      ),
    );
  }

  Widget _createPeerViewTypeSwitch(BuildContext context) {
    return PeerViewDropdown();
  }

  Widget _createMultiSelection() {
    final textColor = Theme.of(context).textTheme.titleLarge?.color;
    final model = Provider.of<PeerTabModel>(context);
    return _hoverAction(
      toolTip: translate('Select'),
      context: context,
      onTap: () {
        model.setMultiSelectionMode(true);
        if (isMobile &&
            !MyTheme.usesAndroidControls(context) &&
            Navigator.canPop(context)) {
          Navigator.pop(context);
        }
      },
      child: SvgPicture.asset(
        "assets/checkbox-outline.svg",
        width: 18,
        height: 18,
        colorFilter: svgColor(textColor),
      ),
    );
  }

  void mobileShowTabVisibilityMenu() {
    final model = gFFI.peerTabModel;
    final items = List<PopupMenuItem>.empty(growable: true);
    for (int i = 0; i < PeerTabModel.maxTabCount; i++) {
      if (!model.isEnabled[i]) continue;
      items.add(PopupMenuItem(
        height: MyTheme.usesAndroidControls(context)
            ? kMinInteractiveDimension
            : kMinInteractiveDimension * 0.8,
        onTap: isOptVisiableFixed
            ? null
            : () => model.setTabVisible(i, !model.isVisibleEnabled[i]),
        enabled: !isOptVisiableFixed,
        child: Row(
          children: [
            Checkbox(
                value: model.isVisibleEnabled[i],
                onChanged: isOptVisiableFixed
                    ? null
                    : (_) {
                        model.setTabVisible(i, !model.isVisibleEnabled[i]);
                        if (Navigator.canPop(context)) {
                          Navigator.pop(context);
                        }
                      }),
            Expanded(child: Text(model.tabTooltip(i))),
          ],
        ),
      ));
    }
    if (mobileTabContextMenuPos != null) {
      showMenu(
          context: context, position: mobileTabContextMenuPos!, items: items);
    }
  }

  Widget visibleContextMenuListener(Widget child) {
    if (!(isDesktop || isWebDesktop)) {
      return GestureDetector(
        behavior: HitTestBehavior.opaque,
        onLongPressDown: (e) {
          final x = e.globalPosition.dx;
          final y = e.globalPosition.dy;
          mobileTabContextMenuPos = RelativeRect.fromLTRB(x, y, x, y);
        },
        onLongPressUp: () {
          mobileShowTabVisibilityMenu();
        },
        child: child,
      );
    } else {
      return Listener(
          behavior: HitTestBehavior.opaque,
          onPointerDown: (e) {
            if (e.kind != ui.PointerDeviceKind.mouse) {
              return;
            }
            if (e.buttons == 2) {
              showRightMenu(
                (CancelFunc cancelFunc) {
                  return visibleContextMenu(cancelFunc);
                },
                target: e.position,
              );
            }
          },
          child: child);
    }
  }

  Widget visibleContextMenu(CancelFunc cancelFunc) {
    final model = Provider.of<PeerTabModel>(context, listen: false);
    final menu = List<MenuEntrySwitchSync>.empty(growable: true);
    for (int i = 0; i < model.orders.length; i++) {
      int tabIndex = model.orders[i];
      if (tabIndex < 0 || tabIndex >= PeerTabModel.maxTabCount) continue;
      if (!model.isEnabled[tabIndex]) continue;
      menu.add(MenuEntrySwitchSync(
          switchType: SwitchType.scheckbox,
          text: model.tabTooltip(tabIndex),
          currentValue: model.isVisibleEnabled[tabIndex],
          setter: (show) async {
            model.setTabVisible(tabIndex, show);
            // Do not hide the current menu (checkbox)
            // cancelFunc();
          },
          enabled: (!isOptVisiableFixed).obs));
    }
    return mod_menu.PopupMenu(
        items: menu
            .map((entry) => entry.build(
                context,
                const MenuConfig(
                  commonColor: MyTheme.accent,
                  height: 20.0,
                  dividerHeight: 12.0,
                )))
            .expand((i) => i)
            .toList());
  }

  Widget createMultiSelectionBar(PeerTabModel model) {
    return Row(
      mainAxisAlignment: MainAxisAlignment.spaceBetween,
      children: [
        if (model.selectedCount > 0)
          Flexible(
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(children: [
                deleteSelection(),
                addSelectionToFav(),
                addSelectionToAb(),
                editSelectionTags(),
              ]),
            ),
          ),
        Row(
          children: [
            selectionCount(model.selectedCount),
            selectAll(model),
            closeSelection(),
          ],
        )
      ],
    );
  }

  Widget deleteSelection() {
    final model = Provider.of<PeerTabModel>(context);
    if (model.currentTab == PeerTabIndex.group.index) {
      return Offstage();
    }
    return _hoverAction(
        context: context,
        toolTip: translate('Delete'),
        onTap: () {
          final tab = model.currentTab;
          final peers = model.selectedPeers;
          final book = tab == PeerTabIndex.ab.index
              ? gFFI.abModel.currentName.value
              : null;
          onSubmit() async {
            if (!mounted ||
                model.currentTab != tab ||
                (book != null && gFFI.abModel.currentName.value != book) ||
                !model.stillSelected(peers)) return;
            switch (tab) {
              case 0:
                for (var p in peers) {
                  await bind.mainRemovePeer(id: p.id);
                }
                await gFFI.abModel.recentDevices
                    .removeMany(peers.map((p) => p.id));
                await bind.mainLoadRecentPeers();
                break;
              case 1:
                final selected = peers.map((p) => p.id).toSet();
                final favs = (await bind.mainGetFav())
                    .where((id) => !selected.contains(id))
                    .toList();
                await bind.mainStoreFav(favs: favs);
                bind.mainLoadFavPeers();
                break;
              case 2:
                for (var p in peers) {
                  await bind.mainRemoveDiscovered(id: p.id);
                }
                bind.mainLoadLanPeers();
                break;
              case 3:
                await gFFI.abModel.deletePeers(peers.map((p) => p.id).toList());
                break;
              default:
                break;
            }
            if (mounted && model.currentTab == tab) {
              model.setMultiSelectionMode(false);
            }
            if (tab != PeerTabIndex.ab.index) {
              showToast(translate('Successful'));
            }
          }

          deleteConfirmDialog(onSubmit, translate('Delete'));
        },
        child: Icon(Icons.delete, color: Colors.red));
  }

  Widget addSelectionToFav() {
    final model = Provider.of<PeerTabModel>(context);
    return Offstage(
      offstage:
          model.currentTab != PeerTabIndex.recent.index, // show based on recent
      child: _hoverAction(
        context: context,
        toolTip: translate('Add to Favorites'),
        onTap: () async {
          final peers = model.selectedPeers;
          final favs = (await bind.mainGetFav()).toSet();
          if (!mounted ||
              model.currentTab != PeerTabIndex.recent.index ||
              !model.stillSelected(peers)) return;
          favs.addAll(peers.map((p) => p.id));
          await bind.mainStoreFav(favs: favs.toList());
          if (mounted &&
              model.currentTab == PeerTabIndex.recent.index &&
              model.stillSelected(peers)) {
            model.setMultiSelectionMode(false);
          }
          showToast(translate('Successful'));
        },
        child: Icon(PeerTabModel.icons[PeerTabIndex.fav.index]),
      ).marginOnly(left: !(isDesktop || isWebDesktop) ? 11 : 6),
    );
  }

  Widget addSelectionToAb() {
    final model = Provider.of<PeerTabModel>(context);
    final addressbooks = gFFI.abModel.addressBooksCanWrite();
    if (model.currentTab == PeerTabIndex.ab.index) {
      addressbooks.remove(gFFI.abModel.currentName.value);
    }
    return Offstage(
      offstage: !gFFI.userModel.isLogin || addressbooks.isEmpty,
      child: _hoverAction(
        context: context,
        toolTip: translate('Add to address book'),
        onTap: () {
          final peers = model.selectedPeers.map((e) => Peer.copy(e)).toList();
          addPeersToAbDialog(peers);
          model.setMultiSelectionMode(false);
        },
        child: Icon(PeerTabModel.icons[PeerTabIndex.ab.index]),
      ).marginOnly(left: !(isDesktop || isWebDesktop) ? 11 : 6),
    );
  }

  Widget editSelectionTags() {
    final model = Provider.of<PeerTabModel>(context);
    return Offstage(
      offstage: !gFFI.userModel.isLogin ||
          model.currentTab != PeerTabIndex.ab.index ||
          gFFI.abModel.currentAbTags.isEmpty,
      child: _hoverAction(
              context: context,
              toolTip: translate('Edit Tag'),
              onTap: () {
                final peers = model.selectedPeers;
                final book = gFFI.abModel.currentName.value;
                editAbTagDialog(List.empty(), (selectedTags) async {
                  if (!mounted ||
                      model.currentTab != PeerTabIndex.ab.index ||
                      gFFI.abModel.currentName.value != book ||
                      !model.stillSelected(peers)) return;
                  await gFFI.abModel.changeTagForPeers(
                      peers.map((p) => p.id).toList(), selectedTags);
                  if (mounted &&
                      model.currentTab == PeerTabIndex.ab.index &&
                      gFFI.abModel.currentName.value == book &&
                      model.stillSelected(peers)) {
                    model.setMultiSelectionMode(false);
                  }
                  showToast(translate('Successful'));
                });
              },
              child: Icon(Icons.tag))
          .marginOnly(left: !(isDesktop || isWebDesktop) ? 11 : 6),
    );
  }

  Widget selectionCount(int count) {
    return Align(
      alignment: Alignment.center,
      child: Text('$count ${translate('Selected')}'),
    );
  }

  Widget selectAll(PeerTabModel model) {
    return Offstage(
      offstage: model.selectedCount >= model.currentTabCachedPeers.length,
      child: _hoverAction(
        context: context,
        toolTip: translate('Select All'),
        onTap: () {
          model.selectAll();
        },
        child: Icon(Icons.select_all),
      ).marginOnly(left: 6),
    );
  }

  Widget closeSelection() {
    final model = Provider.of<PeerTabModel>(context);
    return _hoverAction(
            context: context,
            toolTip: translate('Close'),
            onTap: () {
              model.setMultiSelectionMode(false);
            },
            child: Icon(Icons.clear))
        .marginOnly(left: 6);
  }

  Widget _toggleTags() {
    return _hoverAction(
        context: context,
        toolTip: translate('Toggle Tags'),
        hoverableWhenfalse: hideAbTagsPanel,
        child: Icon(
          Icons.tag_rounded,
          size: 18,
        ),
        onTap: () async {
          await bind.mainSetLocalOption(
              key: kOptionHideAbTagsPanel,
              value: hideAbTagsPanel.value ? defaultOptionNo : "Y");
          hideAbTagsPanel.value = !hideAbTagsPanel.value;
        });
  }

  Widget _openWebConsole() {
    return _hoverAction(
        context: context,
        toolTip: translate('ab_web_console_tip'),
        child: Icon(
          Icons.open_in_new,
          size: 18,
        ),
        onTap: () async {
          final url = await bind.mainGetApiServer();
          if (await canLaunchUrlString(url)) {
            launchUrlString(url);
          }
        });
  }

  bool _showWebConsole(PeerTabModel model) =>
      model.currentTab == PeerTabIndex.ab.index &&
      gFFI.userModel.isLogin &&
      !gFFI.abModel.legacyMode.value &&
      gFFI.abModel.current.canWrite();

  List<Widget> _landscapeRightActions(BuildContext context, double width) {
    final model = Provider.of<PeerTabModel>(context);
    return [
      PeerSearchBar(expanded: width >= 820).marginOnly(right: 8),
      if (model.currentTab == PeerTabIndex.ab.index)
        _createRefresh(
            index: PeerTabIndex.ab, loading: gFFI.abModel.currentAbLoading),
      if (model.currentTab == PeerTabIndex.group.index)
        _createRefresh(
            index: PeerTabIndex.group, loading: gFFI.groupModel.groupLoading),
      if (model.currentTabCachedPeers.isNotEmpty) _createMultiSelection(),
      _createPeerViewTypeSwitch(context),
      if (model.currentTab != PeerTabIndex.recent.index) PeerSortDropdown(),
      if (_showWebConsole(model)) _openWebConsole(),
      if (model.currentTab == PeerTabIndex.ab.index) _toggleTags(),
    ];
  }

  List<Widget> _portraitRightActions(BuildContext context) {
    final model = Provider.of<PeerTabModel>(context);
    final screenWidth = MediaQuery.of(context).size.width;
    final leftIconSize = Theme.of(context).iconTheme.size ?? 24;
    final leftActionsSize =
        (leftIconSize + (4 + 4) * 2) * model.visibleEnabledOrderedIndexs.length;
    final availableWidth = screenWidth - 10 * 2 - leftActionsSize - 2 * 2;
    final searchWidth = 120;
    final otherActionWidth = 18 + 10;

    dropDown(List<Widget> menus) {
      final padding = 6.0;
      final textColor = Theme.of(context).textTheme.titleLarge?.color;
      return PullDownButton(
        buttonBuilder:
            (BuildContext context, Future<void> Function() showMenu) {
          return _hoverAction(
            context: context,
            toolTip: translate('More'),
            child: SvgPicture.asset(
              "assets/chevron_up_chevron_down.svg",
              width: 18,
              height: 18,
              colorFilter: svgColor(textColor),
            ),
            onTap: showMenu,
          );
        },
        routeTheme: PullDownMenuRouteTheme(
            width: menus.length * (otherActionWidth + padding * 2) * 1.0),
        itemBuilder: (context) => [
          PullDownMenuEntryImpl(
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: menus
                  .map((e) =>
                      Material(child: e.paddingSymmetric(horizontal: padding)))
                  .toList(),
            ),
          )
        ],
      );
    }

    // Always show search, refresh
    List<Widget> actions = [
      const PeerSearchBar(),
      if (model.currentTab == PeerTabIndex.ab.index)
        _createRefresh(
            index: PeerTabIndex.ab, loading: gFFI.abModel.currentAbLoading),
      if (model.currentTab == PeerTabIndex.group.index)
        _createRefresh(
            index: PeerTabIndex.group, loading: gFFI.groupModel.groupLoading),
    ];
    final List<Widget> dynamicActions = [
      if (model.currentTabCachedPeers.isNotEmpty) _createMultiSelection(),
      if (model.currentTab != PeerTabIndex.recent.index) PeerSortDropdown(),
      if (_showWebConsole(model)) _openWebConsole(),
      if (model.currentTab == PeerTabIndex.ab.index) _toggleTags()
    ];
    if (MyTheme.usesAndroidControls(context)) {
      return [...actions, ...dynamicActions];
    }
    final rightWidth = availableWidth -
        searchWidth -
        (actions.length == 2 ? otherActionWidth : 0);
    final availablePositions = rightWidth ~/ otherActionWidth;

    if (availablePositions < dynamicActions.length &&
        dynamicActions.length > 1) {
      if (availablePositions < 2) {
        actions.addAll([
          dropDown(dynamicActions),
        ]);
      } else {
        actions.addAll([
          ...dynamicActions.sublist(0, availablePositions - 1),
          dropDown(dynamicActions.sublist(availablePositions - 1)),
        ]);
      }
    } else {
      actions.addAll(dynamicActions);
    }
    return actions;
  }
}

class PeerSearchBar extends StatefulWidget {
  const PeerSearchBar({super.key, this.expanded = false});

  final bool expanded;

  @override
  State<PeerSearchBar> createState() => _PeerSearchBarState();
}

class _PeerSearchBarState extends State<PeerSearchBar> {
  late final FocusNode _focusNode;
  bool _open = false;

  @override
  void initState() {
    super.initState();
    _focusNode = FocusNode(onKeyEvent: (_, event) {
      if (event is KeyDownEvent &&
          event.logicalKey == LogicalKeyboardKey.escape) {
        _close();
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    });
  }

  @override
  void dispose() {
    _focusNode.dispose();
    super.dispose();
  }

  void _close() {
    clearPeerSearch();
    _focusNode.unfocus();
    setState(() => _open = false);
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.expanded && !_open && peerSearchTextController.text.isEmpty) {
      return _hoverAction(
        context: context,
        toolTip: translate('Search'),
        onTap: () {
          setState(() => _open = true);
          _focusNode.requestFocus();
        },
        child: const Icon(Icons.search_rounded, size: 20),
      );
    }
    final theme = Theme.of(context);
    final color = theme.colorScheme.onSurface.withOpacity(.65);
    final android = MyTheme.usesAndroidControls(context);
    final width = widget.expanded
        ? 192.0
        : android
            ? 168.0
            : isMobile
                ? 120.0
                : 148.0;
    final height = android
        ? kMinInteractiveDimension
        : max(32.0, MediaQuery.textScalerOf(context).scale(14) + 16);
    return SizedBox(
      width: width,
      height: height,
      child: Theme(
        data: theme.copyWith(visualDensity: VisualDensity.standard),
        child: TextField(
          controller: peerSearchTextController,
          focusNode: _focusNode,
          onChanged: (value) => peerSearchText.value = value,
          textAlignVertical: TextAlignVertical.center,
          maxLines: 1,
          style: const TextStyle(fontSize: 14),
          cursorHeight: android ? null : 17,
          decoration: InputDecoration(
            contentPadding: const EdgeInsets.symmetric(vertical: 6),
            hintText: translate('Search'),
            hintStyle: TextStyle(fontSize: 14, color: color),
            isDense: true,
            filled: true,
            fillColor: theme.cardColor,
            border: OutlineInputBorder(
                borderRadius: BorderRadius.circular(7),
                borderSide: BorderSide.none),
            focusedBorder: OutlineInputBorder(
                borderRadius: BorderRadius.circular(7),
                borderSide: const BorderSide(color: MyTheme.accent)),
            prefixIconConstraints:
                BoxConstraints.tightFor(width: android ? 40 : 30, height: height),
            prefixIcon: Icon(Icons.search_rounded,
                size: android ? 22 : 18, color: color),
            suffixIconConstraints: BoxConstraints.tightFor(
                width: android ? kMinInteractiveDimension : 28, height: height),
            suffixIcon: ValueListenableBuilder<TextEditingValue>(
              valueListenable: peerSearchTextController,
              builder: (context, value, _) =>
                  widget.expanded && value.text.isEmpty
                      ? const SizedBox.shrink()
                      : IconButton(
                          padding: EdgeInsets.zero,
                          tooltip: translate('Clear'),
                          icon: Icon(Icons.close,
                              size: android ? 20 : 16, color: color),
                          onPressed: _close,
                        ),
            ),
          ),
        ).workaroundFreezeLinuxMint(),
      ),
    );
  }
}

class PeerViewDropdown extends StatefulWidget {
  const PeerViewDropdown({super.key});

  @override
  State<PeerViewDropdown> createState() => _PeerViewDropdownState();
}

class _PeerViewDropdownState extends State<PeerViewDropdown> {
  IconData _viewIcon(PeerUiType type) => switch (type) {
        PeerUiType.grid => Icons.grid_view_rounded,
        PeerUiType.tile => Icons.view_agenda_rounded,
        PeerUiType.list => Icons.view_list_rounded,
      };

  String _viewTitle(PeerUiType type) => switch (type) {
        PeerUiType.grid => translate('Big tiles'),
        PeerUiType.tile => translate('Small tiles'),
        PeerUiType.list => translate('List'),
      };

  Future<void> _selectView(PeerUiType type) async {
    if (!mounted) return;
    setState(() => peerCardUiType.value = type);
    await bind.setLocalFlutterOption(
        k: kOptionPeerCardUiType, v: type.index.toString());
  }

  @override
  Widget build(BuildContext context) {
    if (MyTheme.usesAndroidControls(context)) {
      return Obx(() => PopupMenuButton<PeerUiType>(
            enabled: !isOptionFixed(kOptionPeerCardUiType),
            tooltip: translate('Change view'),
            icon: Icon(_viewIcon(peerCardUiType.value)),
            onSelected: _selectView,
            itemBuilder: (_) => [
              for (final type in PeerUiType.values)
                CheckedPopupMenuItem(
                  value: type,
                  checked: peerCardUiType.value == type,
                  child: Text(_viewTitle(type)),
                ),
            ],
          ));
    }
    final style = TextStyle(
        color: Theme.of(context).textTheme.titleLarge?.color,
        fontSize: MenuConfig.fontSize,
        fontWeight: FontWeight.normal);
    List<PopupMenuEntry> items = List.empty(growable: true);
    items.add(PopupMenuItem(
        height: 36,
        enabled: false,
        child: Text(translate("Change view"), style: style)));
    for (var e in PeerUiType.values) {
      items.add(PopupMenuItem(
          height: 36,
          child: Obx(() => Center(
                child: SizedBox(
                  height: 36,
                  child: getRadio<PeerUiType>(
                      Tooltip(
                          message: _viewTitle(e),
                          child: Icon(_viewIcon(e), size: 18)),
                      e,
                      peerCardUiType.value,
                      dense: true,
                      isOptionFixed(kOptionPeerCardUiType)
                          ? null
                          : (PeerUiType? v) async {
                              if (v != null) {
                                await _selectView(v);
                                if (mounted && Navigator.canPop(context)) {
                                  Navigator.pop(context);
                                }
                              }
                            }),
                ),
              ))));
    }

    var menuPos = RelativeRect.fromLTRB(0, 0, 0, 0);
    return _hoverAction(
        context: context,
        toolTip: translate('Change view'),
        child: Icon(
          _viewIcon(peerCardUiType.value),
          size: 18,
        ),
        onTapDown: (details) {
          final x = details.globalPosition.dx;
          final y = details.globalPosition.dy;
          menuPos = RelativeRect.fromLTRB(x, y, x, y);
        },
        onTap: () => showMenu(
              context: context,
              position: menuPos,
              items: items,
              elevation: 8,
            ));
  }
}

class PeerSortDropdown extends StatefulWidget {
  const PeerSortDropdown({super.key});

  @override
  State<PeerSortDropdown> createState() => _PeerSortDropdownState();
}

class _PeerSortDropdownState extends State<PeerSortDropdown> {
  _PeerSortDropdownState() {
    if (!PeerSortType.values.contains(peerSort.value)) {
      _loadLocalOptions();
    }
  }

  void _loadLocalOptions() {
    peerSort.value = PeerSortType.remoteId;
    bind.setLocalFlutterOption(
      k: kOptionPeerSorting,
      v: peerSort.value,
    );
  }

  Future<void> _selectSort(String value) async {
    peerSort.value = value;
    await bind.setLocalFlutterOption(k: kOptionPeerSorting, v: value);
  }

  @override
  Widget build(BuildContext context) {
    if (MyTheme.usesAndroidControls(context)) {
      return PopupMenuButton<String>(
        tooltip: translate('Sort by'),
        icon: const Icon(Icons.sort_rounded),
        onSelected: _selectSort,
        itemBuilder: (_) => [
          for (final option in PeerSortType.values)
            CheckedPopupMenuItem(
              value: option,
              checked: peerSort.value == option,
              child: Text(translate(option)),
            ),
        ],
      );
    }
    final style = TextStyle(
        color: Theme.of(context).textTheme.titleLarge?.color,
        fontSize: MenuConfig.fontSize,
        fontWeight: FontWeight.normal);
    List<PopupMenuEntry> items = List.empty(growable: true);
    items.add(PopupMenuItem(
        height: 36,
        enabled: false,
        child: Text(translate("Sort by"), style: style)));
    for (var e in PeerSortType.values) {
      items.add(PopupMenuItem(
          height: 36,
          child: Obx(() => Center(
                child: SizedBox(
                  height: 36,
                  child: getRadio(
                      Text(translate(e), style: style), e, peerSort.value,
                      dense: true, (String? v) async {
                    if (v != null) await _selectSort(v);
                  }),
                ),
              ))));
    }

    var menuPos = RelativeRect.fromLTRB(0, 0, 0, 0);
    return _hoverAction(
      context: context,
      toolTip: translate('Sort by'),
      child: Icon(
        Icons.sort_rounded,
        size: 18,
      ),
      onTapDown: (details) {
        final x = details.globalPosition.dx;
        final y = details.globalPosition.dy;
        menuPos = RelativeRect.fromLTRB(x, y, x, y);
      },
      onTap: () => showMenu(
        context: context,
        position: menuPos,
        items: items,
        elevation: 8,
      ),
    );
  }
}

class RefreshWidget extends StatefulWidget {
  final VoidCallback onPressed;
  final Widget child;
  final RxBool? spinning;
  const RefreshWidget(
      {super.key, required this.onPressed, required this.child, this.spinning});

  @override
  State<RefreshWidget> createState() => RefreshWidgetState();
}

class RefreshWidgetState extends State<RefreshWidget> {
  double turns = 0.0;
  bool hover = false;

  StreamSubscription<bool>? _subscription;

  @override
  void initState() {
    super.initState();
    _listen();
  }

  @override
  void didUpdateWidget(RefreshWidget oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.spinning, widget.spinning)) {
      _subscription?.cancel();
      _listen();
    }
  }

  void _listen() {
    if (widget.spinning?.value == true) turns += 1;
    _subscription = widget.spinning?.listen((spinning) {
      if (spinning && mounted) setState(() => turns += 1);
    });
  }

  @override
  void dispose() {
    _subscription?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final deco = BoxDecoration(
      color: Theme.of(context).colorScheme.background,
      borderRadius: BorderRadius.circular(6),
    );
    final android = MyTheme.usesAndroidControls(context);
    return AnimatedRotation(
        turns: turns,
        duration: const Duration(milliseconds: 200),
        onEnd: () {
          if (widget.spinning?.value == true && mounted) {
            setState(() => turns += 1.0);
          }
        },
        child: Container(
          padding: android ? EdgeInsets.zero : const EdgeInsets.all(4),
          margin: android
              ? EdgeInsets.zero
              : const EdgeInsets.symmetric(horizontal: 1),
          decoration: hover ? deco : null,
          child: InkWell(
              onTap: () {
                if (mounted) setState(() => turns += 1.0);
                widget.onPressed();
              },
              onHover: (value) {
                if (mounted) {
                  setState(() {
                    hover = value;
                  });
                }
              },
              child: android
                  ? SizedBox.square(
                      dimension: kMinInteractiveDimension,
                      child: Center(child: widget.child),
                    )
                  : widget.child),
        ));
  }
}

Widget _hoverAction(
    {required BuildContext context,
    required Widget child,
    required Function() onTap,
    required String toolTip,
    GestureTapDownCallback? onTapDown,
    RxBool? hoverableWhenfalse,
    EdgeInsetsGeometry padding = const EdgeInsets.all(4.0)}) {
  final android = MyTheme.usesAndroidControls(context);
  final hover = false.obs;
  final deco = BoxDecoration(
    color: Theme.of(context).colorScheme.background,
    borderRadius: BorderRadius.circular(6),
  );
  return Tooltip(
    message: toolTip,
    child: Obx(
      () => Container(
          margin: android
              ? EdgeInsets.zero
              : const EdgeInsets.symmetric(horizontal: 1),
          decoration:
              (hover.value || hoverableWhenfalse?.value == false) ? deco : null,
          child: InkWell(
              onHover: (value) => hover.value = value,
              onTap: onTap,
              onTapDown: onTapDown,
              child: android
                  ? SizedBox.square(
                      dimension: kMinInteractiveDimension,
                      child: Center(child: child),
                    )
                  : Padding(padding: padding, child: child))),
    ),
  );
}

class PullDownMenuEntryImpl extends StatelessWidget
    implements PullDownMenuEntry {
  final Widget child;
  const PullDownMenuEntryImpl({super.key, required this.child});

  @override
  Widget build(BuildContext context) {
    return child;
  }
}
