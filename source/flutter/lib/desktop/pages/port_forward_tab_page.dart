import 'dart:convert';

import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:flutter_hbb/desktop/pages/desktop_session_release.dart';
import 'package:flutter_hbb/desktop/pages/port_forward_page.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/utils/multi_window_manager.dart';
import 'package:get/get.dart';

class PortForwardTabPage extends StatefulWidget {
  final Map<String, dynamic> params;

  const PortForwardTabPage({Key? key, required this.params}) : super(key: key);

  @override
  State<PortForwardTabPage> createState() => _PortForwardTabPageState(params);
}

class _PortForwardTabPageState extends State<PortForwardTabPage> {
  late final DesktopTabController tabController;
  final _pages = <String, PortForwardPage>{};
  final _releases = DesktopSessionReleases<(String, bool)>();

  static const IconData selectedIcon = Icons.forward_sharp;
  static const IconData unselectedIcon = Icons.forward_outlined;

  _PortForwardTabPageState(Map<String, dynamic> params) {
    tabController =
        Get.put(DesktopTabController(tabType: DesktopTabType.portForward));
    tabController.onSelected = (id) {
      WindowController.fromWindowId(windowId())
          .setTitle(getWindowNameWithId(id));
    };
    tabController.onRemoved = (_, id) => _closeTab(desktopSessionPeer(id));
    _addPage(params);
  }

  void _addPage(Map<String, dynamic> params) {
    final String id = params['id'];
    final peer = desktopSessionPeer(id);
    // A close and reopen can share a frame, including a change of mode.
    final page = PortForwardPage(
      key: UniqueKey(),
      id: id,
      password: params['password'],
      loginMethod: params['loginMethod'] ?? '',
      isSharedPassword: params['isSharedPassword'],
      tabController: tabController,
      isRDP: params['isRDP'],
      forceRelay: params['forceRelay'],
      connToken: params['connToken'],
    );
    _pages[peer] = page;
    tabController.add(TabInfo(
      key: id,
      label: id,
      selectedIcon: selectedIcon,
      unselectedIcon: unselectedIcon,
      page: _releases.afterRelease((peer, page.isRDP), page,
          isCurrent: () => identical(_pages[peer], page)),
    ));
  }

  @override
  void initState() {
    super.initState();

    rustDeskWinManager.setMethodHandler((call, fromWindowId) async {
      if (!mounted) return;
      if (call.method == kWindowEventNewPortForward) {
        final args = jsonDecode(call.arguments);
        final id = args['id'];
        final isRDP = args['isRDP'];
        windowOnTop(windowId());
        final existing = _pages[desktopSessionPeer(id)];
        if (existing != null) {
          tabController.jumpToByKey(existing.id);
          if (existing.isRDP != isRDP) {
            // Tabs and close notifications are addressed by peer ID. Never
            // interrupt a running tunnel to switch modes implicitly.
            final tcp = translate('TCP tunneling');
            showToast(
              translate(
                      'Close the %current% tab for this device before opening %requested%.')
                  .replaceAll('%current%', existing.isRDP ? 'RDP' : tcp)
                  .replaceAll('%requested%', isRDP ? 'RDP' : tcp),
              timeout: const Duration(seconds: 5),
            );
          }
          return;
        }
        _addPage(args);
      } else if (call.method == "onDestroy") {
        await _closeAll();
      } else if (call.method == kWindowActionRebuild) {
        reloadCurrentWindow();
      }
    });
    if (!isLinux) {
      Future.delayed(Duration.zero, () {
        if (!mounted || tabController.length == 0) return;
        restoreWindowPosition(WindowType.PortForward, windowId: windowId());
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final child = Scaffold(
      backgroundColor: Theme.of(context).colorScheme.background,
      body: DesktopTab(
        controller: tabController,
        onWindowCloseButton: () async {
          final tabs = tabController.state.value.tabs;
          if (tabs.length > 1 &&
              mainGetLocalBoolOptionSync(kOptionEnableConfirmClosingTabs)) {
            // The main window can open another tunnel while the dialog is up.
            final requested = tabs.toSet();
            if (!await closeConfirmDialog() ||
                !mounted ||
                !tabs.every(requested.contains)) return false;
          }
          await _closeAll();
          return mounted && tabController.length == 0;
        },
        tail: AddButton(),
        selectedBorderColor: MyTheme.accent,
        labelGetter: DesktopTab.tablabelGetter,
      ),
    );
    final tabWidget = isLinux
        ? buildVirtualWindowFrame(
            context,
            Scaffold(
                backgroundColor: Theme.of(context).colorScheme.background,
                body: child),
          )
        : workaroundWindowBorder(
            context,
            Container(
              decoration: BoxDecoration(
                  border: Border.all(color: MyTheme.color(context).border!)),
              child: child,
            ));
    return isMacOS || kUseCompatibleUiMode
        ? tabWidget
        : Obx(
            () => SubWindowDragToResizeArea(
              child: tabWidget,
              resizeEdgeSize: stateGlobal.resizeEdgeSize.value,
              enableResizeEdges: subWindowManagerEnableResizeEdges,
              windowId: stateGlobal.windowId,
            ),
          );
  }

  // A hidden window may keep its element tree without drawing another frame.
  // Detach the exact pages now, before another tab can reuse their peer IDs.
  Future<void> _release(Iterable<String> peers) {
    final closes = <Future<void>>[];
    for (final peer in peers) {
      final page = _pages.remove(peer);
      if (page == null) continue;
      final close = page.closeSession();
      if (close == null) continue;
      closes.add(_releases.track((peer, page.isRDP), close.id, close.result));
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

  int windowId() {
    return widget.params["windowId"];
  }
}
