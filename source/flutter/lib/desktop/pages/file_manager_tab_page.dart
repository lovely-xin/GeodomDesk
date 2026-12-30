import 'dart:async';
import 'dart:convert';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_hbb/desktop/pages/desktop_session_release.dart';
import 'package:flutter_hbb/desktop/pages/file_manager_page.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/utils/multi_window_manager.dart';
import 'package:get/get.dart';

import '../../models/platform_model.dart';

/// File Transfer for multi tabs
class FileManagerTabPage extends StatefulWidget {
  final Map<String, dynamic> params;

  const FileManagerTabPage({Key? key, required this.params}) : super(key: key);

  @override
  State<FileManagerTabPage> createState() => _FileManagerTabPageState();
}

class _FileManagerTabPageState extends State<FileManagerTabPage> {
  late final DesktopTabController tabController;
  final _pages = <String, ({String id, GlobalKey<FileManagerPageState> key})>{};
  final _releases = DesktopSessionReleases<String>();

  void _openTab(Map<String, dynamic> params) {
    final String id = params['id'];
    final peer = desktopSessionPeer(id);
    final existing = _pages[peer];
    if (existing != null) {
      tabController.jumpToByKey(existing.id);
      return;
    }
    final key = GlobalKey<FileManagerPageState>();
    _pages[peer] = (id: id, key: key);
    final page = FileManagerPage(
      key: key,
      id: id,
      password: params['password'],
      loginMethod: params['loginMethod'] ?? '',
      isSharedPassword: params['isSharedPassword'],
      tabController: tabController,
      forceRelay: params['forceRelay'],
      connToken: params['connToken'],
    );
    tabController.add(TabInfo(
      key: id,
      label: id,
      selectedIcon: Icons.file_copy_sharp,
      unselectedIcon: Icons.file_copy_outlined,
      onTabCloseButton: () => tabController.closeBy(id),
      page: _releases.afterRelease(peer, page,
          isCurrent: () => _pages[peer]?.key == key),
    ));
  }

  @override
  void initState() {
    super.initState();
    tabController =
        Get.put(DesktopTabController(tabType: DesktopTabType.fileTransfer));
    tabController.onSelected = (id) {
      WindowController.fromWindowId(windowId())
          .setTitle(getWindowNameWithId(id));
    };
    tabController.onRemoved = (_, id) => _closeTab(desktopSessionPeer(id));
    _openTab(widget.params);
    rustDeskWinManager.setMethodHandler((call, fromWindowId) async {
      if (!mounted) return;
      if (call.method == kWindowEventNewFileTransfer) {
        windowOnTop(windowId());
        _openTab(jsonDecode(call.arguments));
      } else if (call.method == "onDestroy") {
        await _closeAll();
      } else if (call.method == kWindowActionRebuild) {
        reloadCurrentWindow();
      }
    });
    if (!isLinux) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted) return;
        restoreWindowPosition(WindowType.FileTransfer, windowId: windowId());
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final child = Scaffold(
        backgroundColor: Theme.of(context).cardColor,
        body: DesktopTab(
          controller: tabController,
          onWindowCloseButton: handleWindowCloseButton,
          tail: const AddButton(),
          selectedBorderColor: MyTheme.accent,
          labelGetter: DesktopTab.tablabelGetter,
        ));
    final tabWidget = isLinux
        ? buildVirtualWindowFrame(context, child)
        : workaroundWindowBorder(
            context,
            Container(
              decoration: BoxDecoration(
                  border: Border.all(color: MyTheme.color(context).border!)),
              child: child,
            ));
    return isMacOS || kUseCompatibleUiMode
        ? tabWidget
        : SubWindowDragToResizeArea(
            child: tabWidget,
            resizeEdgeSize: stateGlobal.resizeEdgeSize.value,
            enableResizeEdges: subWindowManagerEnableResizeEdges,
            windowId: stateGlobal.windowId,
          );
  }

  int windowId() => widget.params["windowId"];

  // A minimized window may not draw another frame. Start closing native
  // sessions when tabs are removed, even if dispose has not run yet.
  Future<void> _release(Iterable<String> peers) {
    final closes = <Future<void>>[];
    for (final peer in peers) {
      final page = _pages.remove(peer)?.key.currentState;
      if (page == null) continue;
      closes.add(_releases.track(peer, page.sessionId, page.closeSession()));
    }
    return _releases.waitForWindow(tabController, closes);
  }

  Future<void> _closeTab(String peer) async {
    final last = tabController.length == 0;
    await _release([peer]);
    if (last && mounted && tabController.length == 0 &&
        tabController.pendingWindowClose == null) {
      await WindowController.fromWindowId(windowId()).close();
    }
  }

  Future<void> _closeAll() {
    final closing = _release(_pages.keys.toList());
    tabController.clear();
    return closing;
  }

  Future<bool> handleWindowCloseButton() async {
    final tabs = tabController.state.value.tabs;
    if (tabs.length > 1 &&
        option2bool(kOptionEnableConfirmClosingTabs,
            bind.mainGetLocalOption(key: kOptionEnableConfirmClosingTabs))) {
      final requested = tabs.toSet();
      if (!await closeConfirmDialog() ||
          !mounted ||
          !tabs.every(requested.contains)) return false;
    }
    await _closeAll();
    return mounted && tabController.length == 0;
  }
}
