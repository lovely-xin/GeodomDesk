// original cm window in Sciter version.

import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/widgets/audio_input.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/main.dart' show ensureCmTitleBar, minimizeCmWindow;
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/cm_file_model.dart';
import 'package:flutter_hbb/utils/platform_channel.dart';
import 'package:get/get.dart';
import 'package:percent_indicator/linear_percent_indicator.dart';
import 'package:provider/provider.dart';
import 'package:window_manager/window_manager.dart';
import 'package:flutter_svg/flutter_svg.dart';

import '../../common.dart';
import '../../common/formatter/id_formatter.dart';
import '../../common/widgets/chat_page.dart';
import '../../models/file_model.dart';
import '../../models/platform_model.dart';
import '../../models/server_model.dart';

/// Set only by this window's own close control, and only once the user has confirmed. Any other
/// way the window can go - a session logout closing every window, the window manager, a native
/// title-bar button this app does not draw - leaves it false, which is the honest answer:
/// nothing in that close says who asked for it. It lives at file scope because the control that
/// sets it (`ConnectionManagerState`) and the handler that reads it (`_DesktopServerPageState`)
/// are different widgets.
bool _cmClosedByOperator = false;

class DesktopServerPage extends StatefulWidget {
  const DesktopServerPage({Key? key}) : super(key: key);

  @override
  State<DesktopServerPage> createState() => _DesktopServerPageState();
}

class _DesktopServerPageState extends State<DesktopServerPage>
    with WindowListener, AutomaticKeepAliveClientMixin {
  final tabController = gFFI.serverModel.tabController;
  bool _closing = false;

  _DesktopServerPageState() {
    Get.put<DesktopTabController>(tabController);
    tabController.onRemoved = (_, id) {
      onRemoveId(id);
    };
  }

  @override
  void initState() {
    windowManager.addListener(this);
    super.initState();
  }

  @override
  void dispose() {
    windowManager.removeListener(this);
    super.dispose();
  }

  @override
  void onWindowRestore() {
    // A terminal may have started minimized and been opened from the taskbar.
    unawaited(ensureCmTitleBar());
  }

  @override
  void onWindowClose() async {
    if (_closing) return;
    final model = gFFI.serverModel;
    // Linux session logout also closes its windows. The in-app close button
    // handles tunnel-only dismissal separately there.
    if (!isLinux && !_cmClosedByOperator && model.hasOnlyAuthorizedTunnels) {
      await model.dismissCmWindow();
      return;
    }
    _closing = true;
    final byOperator = _cmClosedByOperator || !isLinux;
    try {
      await Future.wait([model.closeAll(byOperator: byOperator), gFFI.close()]);
    } catch (error, stackTrace) {
      debugPrintStack(
          label: 'Closing connection manager: $error', stackTrace: stackTrace);
    } finally {
      if (isMacOS) {
        RdPlatformChannel.instance.terminate();
      } else {
        await windowManager.setPreventClose(false);
        await windowManager.close();
      }
    }
    super.onWindowClose();
  }

  void onRemoveId(String id) {
    if (tabController.state.value.tabs.isEmpty) {
      windowManager.close();
    }
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return MultiProvider(
      providers: [
        ChangeNotifierProvider.value(value: gFFI.serverModel),
        ChangeNotifierProvider.value(value: gFFI.chatModel),
      ],
      child: Consumer<ServerModel>(
        builder: (context, serverModel, child) {
          final body = Scaffold(
            backgroundColor: Theme.of(context).colorScheme.background,
            body: ConnectionManager(),
          );
          return isLinux
              ? buildVirtualWindowFrame(context, body)
              : workaroundWindowBorder(
                  context,
                  Container(
                    decoration: BoxDecoration(
                        border:
                            Border.all(color: MyTheme.color(context).border!)),
                    child: body,
                  ));
        },
      ),
    );
  }

  @override
  bool get wantKeepAlive => true;
}

class ConnectionManager extends StatefulWidget {
  @override
  State<StatefulWidget> createState() => ConnectionManagerState();
}

class ConnectionManagerState extends State<ConnectionManager>
    with WidgetsBindingObserver {
  final RxBool _controlPageBlock = false.obs;
  final RxBool _sidePageBlock = false.obs;

  ConnectionManagerState() {
    gFFI.serverModel.tabController.onSelected = (client_id_str) {
      final client_id = int.tryParse(client_id_str);
      if (client_id != null) {
        final client =
            gFFI.serverModel.clients.firstWhereOrNull((e) => e.id == client_id);
        if (client != null) {
          gFFI.chatModel.changeCurrentKey(MessageKey(client.peerId, client.id));
          if (client.unreadChatMessageCount.value > 0) {
            WidgetsBinding.instance.addPostFrameCallback((_) {
              if (!mounted || !gFFI.serverModel.isSelectedClient(client)) {
                return;
              }
              client.unreadChatMessageCount.value = 0;
              gFFI.chatModel.showChatPage(MessageKey(client.peerId, client.id));
            });
          }
          windowManager.setTitle(getWindowNameWithId(client.peerId));
          gFFI.cmFileModel.updateCurrentClientId(client.id);
        }
      }
    };
    gFFI.chatModel.isConnManager = true;
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    super.didChangeAppLifecycleState(state);
    if (state == AppLifecycleState.resumed) {
      if (!allowRemoteCMModification()) {
        shouldBeBlocked(_controlPageBlock, null);
        shouldBeBlocked(_sidePageBlock, null);
      }
    }
  }

  @override
  void initState() {
    WidgetsBinding.instance.addObserver(this);
    super.initState();
  }

  @override
  void dispose() {
    gFFI.serverModel.tabController.onSelected = null;
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final serverModel = Provider.of<ServerModel>(context);
    final clientsByKey = <String, Client>{};
    final peerIds = <String>{};
    final concurrentPeers = <String>{};
    for (final client in serverModel.clients) {
      clientsByKey[client.id.toString()] = client;
      if (!peerIds.add(client.peerId)) concurrentPeers.add(client.peerId);
    }
    pointerHandler(PointerEvent e) {
      if (serverModel.cmHiddenTimer != null) {
        serverModel.cmHiddenTimer!.cancel();
        serverModel.cmHiddenTimer = null;
        debugPrint("CM hidden timer has been canceled");
      }
    }

    return serverModel.clients.isEmpty
        ? Column(
            children: [
              buildTitleBar(),
              Expanded(
                child: Center(
                  child: Text(translate("Waiting")),
                ),
              ),
            ],
          )
        : Listener(
            onPointerDown: pointerHandler,
            onPointerMove: pointerHandler,
            child: DesktopTab(
              showTitle: false,
              showMaximize: false,
              showMinimize: true,
              showClose: true,
              onWindowCloseButton: handleWindowCloseButton,
              controller: serverModel.tabController,
              selectedBorderColor: MyTheme.accent,
              maxLabelWidth: 100,
              tail: null, //buildScrollJumper(),
              tabBuilder: (key, icon, label, themeConf) {
                final client = clientsByKey[key];
                if (client == null) return label;
                final (typeIcon, typeLabel) = _connectionType(client.type_());
                final pending = !client.authorized &&
                    !client.disconnected &&
                    !client.declined;
                return Tooltip(
                  message:
                      '${translate(typeLabel)} · ${formatID(client.peerId)} · #$key',
                  waitDuration: const Duration(milliseconds: 400),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(pending ? Icons.schedule_rounded : typeIcon,
                          size: 15,
                          color: pending
                              ? Theme.of(context).colorScheme.primary
                              : Theme.of(context).hintColor),
                      const SizedBox(width: 5),
                      label,
                      if (concurrentPeers.contains(client.peerId))
                        _connectionNumber(client.id),
                      unreadMessageCountBuilder(client.unreadChatMessageCount)
                          .marginOnly(left: 4),
                    ],
                  ),
                );
              },
              pageViewBuilder: (pageView) => LayoutBuilder(
                builder: (context, constrains) {
                  var borderWidth = 0.0;
                  if (constrains.maxWidth >
                      kConnectionManagerWindowSizeClosedChat.width) {
                    borderWidth = kConnectionManagerWindowSizeOpenChat.width -
                        constrains.maxWidth;
                  } else {
                    borderWidth = kConnectionManagerWindowSizeClosedChat.width -
                        constrains.maxWidth;
                  }
                  if (borderWidth < 0 || borderWidth > 50) {
                    borderWidth = 0;
                  }
                  final realClosedWidth = min(
                      constrains.maxWidth,
                      kConnectionManagerWindowSizeClosedChat.width -
                          borderWidth);
                  final realChatPageWidth =
                      constrains.maxWidth - realClosedWidth;
                  final row = Row(children: [
                    if (constrains.maxWidth >
                        kConnectionManagerWindowSizeClosedChat.width)
                      Consumer<ChatModel>(
                          builder: (_, model, child) => SizedBox(
                                width: realChatPageWidth,
                                child: allowRemoteCMModification()
                                    ? buildSidePage()
                                    : buildRemoteBlock(
                                        child: buildSidePage(),
                                        block: _sidePageBlock,
                                        mask: true),
                              )),
                    SizedBox(
                      width: realClosedWidth,
                      child: allowRemoteCMModification()
                          ? pageView
                          : buildRemoteBlock(
                              child: _buildKeyEventBlock(pageView),
                              block: _controlPageBlock,
                              mask: false,
                            ),
                    ),
                  ]);
                  return Container(
                    color: Theme.of(context).scaffoldBackgroundColor,
                    child: row,
                  );
                },
              ),
            ),
          );
  }

  Widget buildSidePage() {
    final selected = gFFI.serverModel.tabController.state.value.selected;
    if (selected < 0 || selected >= gFFI.serverModel.clients.length) {
      return Offstage();
    }
    final clientType = gFFI.serverModel.clients[selected].type_();
    if (clientType == ClientType.file) {
      return _FileTransferLogPage();
    } else {
      return ChatPage(type: ChatPageType.desktopCM);
    }
  }

  Widget _buildKeyEventBlock(Widget child) {
    return ExcludeFocus(child: child, excluding: true);
  }

  Widget buildTitleBar() {
    return SizedBox(
      height: kDesktopRemoteTabBarHeight,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          const _AppIcon(),
          Expanded(
            child: GestureDetector(
              onPanStart: (d) {
                windowManager.startDragging();
              },
              child: Container(
                color: Theme.of(context).colorScheme.background,
              ),
            ),
          ),
          const SizedBox(
            width: 4.0,
          ),
          const _CloseButton()
        ],
      ),
    );
  }

  Widget buildScrollJumper() {
    final offstage = gFFI.serverModel.clients.length < 2;
    final sc = gFFI.serverModel.tabController.state.value.scrollController;
    return Offstage(
        offstage: offstage,
        child: Row(
          children: [
            ActionIcon(
                icon: Icons.arrow_left, iconSize: 22, onTap: sc.backward),
            ActionIcon(
                icon: Icons.arrow_right, iconSize: 22, onTap: sc.forward),
          ],
        ));
  }

  Future<bool> handleWindowCloseButton() async {
    final model = gFFI.serverModel;
    if (model.hasOnlyAuthorizedTunnels) {
      await model.dismissCmWindow();
      return false;
    }
    final tabController = model.tabController;
    final connLength = tabController.length;
    if (connLength <= 1) {
      _cmClosedByOperator = true;
      windowManager.close();
      return true;
    } else {
      final bool res;
      if (!option2bool(kOptionEnableConfirmClosingTabs,
          bind.mainGetLocalOption(key: kOptionEnableConfirmClosingTabs))) {
        res = true;
      } else {
        res = await closeConfirmDialog();
      }
      if (res) {
        // After the dialog, never before it: an external close while it is open must not
        // inherit an intent the user had not expressed yet.
        _cmClosedByOperator = true;
        windowManager.close();
      }
      return res;
    }
  }
}

Widget buildConnectionCard(Client client) {
  return Consumer<ServerModel>(
    key: ValueKey(client.id),
    builder: (context, value, child) => Padding(
      padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Expanded(
            child: SingleChildScrollView(
              primary: false,
              child: Column(children: [
                _CmHeader(client: client),
                if (value.hasOnlyAuthorizedTunnels &&
                    client.authorized &&
                    !client.disconnected &&
                    client.type_() == ClientType.portForward)
                  Builder(builder: (context) {
                    final theme = Theme.of(context);
                    final isDark = theme.brightness == Brightness.dark;
                    final tint =
                        isDark ? const Color(0xFF58A6FF) : MyTheme.accent;
                    return Container(
                      margin: const EdgeInsets.symmetric(
                          horizontal: 5.0, vertical: 2.0),
                      padding: const EdgeInsets.symmetric(
                          horizontal: 10.0, vertical: 7.0),
                      decoration: BoxDecoration(
                        color: tint.withOpacity(isDark ? 0.14 : 0.08),
                        borderRadius: BorderRadius.circular(8.0),
                        border: Border.all(
                            color: tint.withOpacity(isDark ? 0.28 : 0.20)),
                      ),
                      child: Row(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Icon(Icons.info_outline_rounded,
                                  size: 14, color: tint)
                              .marginOnly(right: 6, top: 1.5),
                          Expanded(
                            child: Text(
                              translate(
                                  'Closing this window hides it to the background; active tunnels keep running.'),
                              style: theme.textTheme.bodySmall?.copyWith(
                                fontSize: 11.5,
                                height: 1.35,
                                color: theme.textTheme.bodyMedium?.color
                                    ?.withOpacity(0.85),
                              ),
                            ),
                          ),
                        ],
                      ),
                    );
                  }),
                if (!client.disconnected &&
                    (client.type_() == ClientType.remote ||
                        client.type_() == ClientType.camera))
                  _PrivilegeBoard(client: client),
              ]),
            ),
          ),
          _CmControlPanel(client: client),
        ],
      ),
    ),
  );
}

class _AppIcon extends StatelessWidget {
  const _AppIcon({Key? key}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return Container(
      margin: EdgeInsets.symmetric(horizontal: 4.0),
      child: loadIcon(30),
    );
  }
}

class _CloseButton extends StatelessWidget {
  const _CloseButton({Key? key}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return IconButton(
      onPressed: () {
        windowManager.close();
      },
      icon: const Icon(
        IconFont.close,
        size: 18,
      ),
      splashColor: Colors.transparent,
      hoverColor: Colors.transparent,
    );
  }
}

(IconData, String) _connectionType(ClientType type) => switch (type) {
      ClientType.remote => (
          Icons.desktop_windows_outlined,
          'Control Remote Desktop'
        ),
      ClientType.file => (Icons.folder_outlined, 'Transfer file'),
      ClientType.camera => (Icons.videocam_outlined, 'View camera'),
      ClientType.portForward => (Icons.swap_horiz_rounded, 'TCP tunneling'),
      ClientType.terminal => (Icons.terminal_rounded, 'Terminal'),
    };

bool _hasParallelSessions(Client client) => gFFI.serverModel.clients
    .any((other) => other.id != client.id && other.peerId == client.peerId);

Widget _connectionNumber(int id) => Padding(
      padding: const EdgeInsetsDirectional.only(start: 5),
      child: Text('#$id',
          maxLines: 1,
          textDirection: TextDirection.ltr,
          style: const TextStyle(
            fontSize: 11,
            fontFeatures: [FontFeature.tabularFigures()],
          )),
    );

class _CmHeader extends StatefulWidget {
  final Client client;

  const _CmHeader({required this.client});

  @override
  State<_CmHeader> createState() => _CmHeaderState();
}

class _CmHeaderState extends State<_CmHeader> {
  Client get client => widget.client;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !gFFI.serverModel.isSelectedClient(client)) return;
      gFFI.serverModel.tabController.onSelected?.call(client.id.toString());
    });
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final dark = theme.brightness == Brightness.dark;
    final type = client.type_();
    final (icon, label) = _connectionType(type);
    final name = client.name.trim();
    final peerId = formatID(client.peerId);
    final active = client.authorized && !client.disconnected;
    final hasSidePanel = type == ClientType.remote ||
        type == ClientType.file ||
        type == ClientType.camera;
    final color = client.disconnected
        ? theme.disabledColor
        : active
            ? (dark ? const Color(0xFF61D8B3) : const Color(0xFF087458))
            : (dark ? const Color(0xFFF8C279) : const Color(0xFF8B4C09));
    final status = client.disconnected
        ? 'Disconnected'
        : active
            ? 'Connected'
            : client.declined
                ? 'Waiting'
                : 'Request access to your device';
    return Container(
      margin: const EdgeInsets.fromLTRB(4, 8, 4, 8),
      clipBehavior: Clip.antiAlias,
      decoration: BoxDecoration(
        border: Border.all(color: theme.dividerColor),
        color: theme.cardColor,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            color: dark ? const Color(0xFF183962) : const Color(0xFF124993),
            padding: const EdgeInsets.all(12),
            child: Row(children: [
              _buildClientAvatar(name),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Tooltip(
                      message: name.isEmpty ? peerId : name,
                      child: Text(
                        name.isEmpty ? peerId : name,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                            color: Colors.white,
                            fontSize: 16,
                            fontWeight: FontWeight.w600),
                      ),
                    ),
                    if (name.isNotEmpty)
                      Tooltip(
                        message: client.peerId,
                        child: Text(peerId,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                                color: Color(0xFFE0ECFF), fontSize: 13)),
                      ),
                  ],
                ),
              ),
              if (client.authorized && hasSidePanel)
                IconButton(
                  tooltip: translate(
                      type == ClientType.file ? 'Transfer file' : 'Chat'),
                  constraints:
                      const BoxConstraints.tightFor(width: 32, height: 36),
                  padding: const EdgeInsets.all(5),
                  onPressed: () => checkClickTime(client, () {
                    if (type == ClientType.file) {
                      gFFI.chatModel.toggleCMFilePage();
                    } else {
                      gFFI.chatModel.toggleCMChatPage(
                          MessageKey(client.peerId, client.id));
                    }
                  }),
                  icon: SvgPicture.asset(type == ClientType.file
                      ? 'assets/file_transfer.svg'
                      : 'assets/chat2.svg'),
                ),
            ]),
          ),
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 10, 12, 0),
            child: Row(children: [
              Icon(icon, size: 17),
              const SizedBox(width: 7),
              Expanded(
                  child: Text(translate(label),
                      style: const TextStyle(
                          fontSize: 13, fontWeight: FontWeight.w600))),
              if (_hasParallelSessions(client)) _connectionNumber(client.id),
            ]),
          ),
          if (client.portForward.isNotEmpty)
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 4, 12, 0),
              child: Text(client.portForward,
                  textDirection: TextDirection.ltr,
                  style: theme.textTheme.bodySmall),
            ),
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 8, 12, 12),
            child: Row(children: [
              Icon(
                  client.disconnected
                      ? Icons.link_off_rounded
                      : active
                          ? Icons.check_circle_outline
                          : Icons.schedule_rounded,
                  color: color,
                  size: 17),
              const SizedBox(width: 7),
              Expanded(
                  child: Text(translate(status),
                      style: TextStyle(color: color, fontSize: 13))),
              if (client.authorized) ...[
                const SizedBox(width: 4),
                if (active)
                  _ElapsedTime(client: client)
                else
                  Text(formatDurationToTime(client.connectedFor)),
              ],
            ]),
          ),
        ],
      ),
    );
  }

  Widget _buildClientAvatar(String name) {
    final fallback = Container(
      width: 40,
      height: 40,
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: Colors.white.withOpacity(0.16),
        borderRadius: BorderRadius.circular(10),
      ),
      child: name.isEmpty
          ? const Icon(Icons.person_outline, color: Colors.white)
          : Text(name.characters.first,
              style: const TextStyle(
                  fontSize: 20,
                  fontWeight: FontWeight.w600,
                  color: Colors.white)),
    );
    return buildAvatarWidget(
            avatar: client.avatar,
            size: 40,
            borderRadius: 10,
            fallback: fallback) ??
        fallback;
  }
}

// Only the mounted, connected page needs a tick. Off-screen tabs retain their
// elapsed time on Client without waking the UI every second.
class _ElapsedTime extends StatefulWidget {
  final Client client;

  const _ElapsedTime({required this.client});

  @override
  State<_ElapsedTime> createState() => _ElapsedTimeState();
}

class _ElapsedTimeState extends State<_ElapsedTime>
    with WidgetsBindingObserver {
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) => _schedule();

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _schedule();
  }

  void _schedule() {
    final state = WidgetsBinding.instance.lifecycleState;
    if (!TickerMode.of(context) ||
        state == AppLifecycleState.hidden ||
        state == AppLifecycleState.paused) {
      _timer?.cancel();
      _timer = null;
      return;
    }
    _timer ??=
        Timer.periodic(const Duration(seconds: 1), (_) => setState(() {}));
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => Text(
        formatDurationToTime(widget.client.connectedFor),
        textDirection: TextDirection.ltr,
        style: const TextStyle(
            fontSize: 13, fontFeatures: [FontFeature.tabularFigures()]),
      );
}

class _PrivilegeBoard extends StatefulWidget {
  final Client client;

  const _PrivilegeBoard({Key? key, required this.client}) : super(key: key);

  @override
  State<StatefulWidget> createState() => _PrivilegeBoardState();
}

class _PrivilegeBoardState extends State<_PrivilegeBoard> {
  Client get client => widget.client;

  Widget buildPermissionIcon(bool enabled, IconData iconData,
      Function(bool)? onTap, String tooltipText,
      {required bool canModify}) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    final foreground = enabled
        ? (dark ? const Color(0xFF92C2FF) : const Color(0xFF125BB8))
        : Theme.of(context).textTheme.bodySmall?.color ?? Colors.grey;
    final radius = BorderRadius.circular(8);
    return Tooltip(
      message: "$tooltipText: ${enabled ? "ON" : "OFF"}",
      waitDuration: const Duration(milliseconds: 250),
      child: Semantics(
        toggled: enabled,
        enabled: canModify,
        button: true,
        child: Material(
          color: foreground.withOpacity(enabled ? 0.13 : 0.06),
          borderRadius: radius,
          child: InkWell(
            borderRadius: radius,
            onTap: canModify
                ? () => checkClickTime(client, () {
                      if (mounted) onTap?.call(!enabled);
                    })
                : null,
            child: Stack(
              alignment: Alignment.center,
              children: [
                Icon(iconData, color: foreground, size: 22),
                if (enabled)
                  PositionedDirectional(
                    end: 4,
                    bottom: 4,
                    child: Icon(Icons.check, color: foreground, size: 12),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final crossAxisCount = 4;
    final spacing = 10.0;
    final canModifyPermission =
        bind.mainGetBuildinOption(key: kOptionEnablePermChangeInAcceptWindow) !=
            'N';
    return Container(
      width: double.infinity,
      margin: const EdgeInsets.all(4),
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        borderRadius: BorderRadius.circular(12),
        color: Theme.of(context).cardColor,
        border: Border.all(color: Theme.of(context).dividerColor),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Text(translate("Permissions"),
              style:
                  const TextStyle(fontSize: 14, fontWeight: FontWeight.w600)),
          const SizedBox(height: 10),
          GridView.count(
            shrinkWrap: true,
            primary: false,
            physics: const NeverScrollableScrollPhysics(),
            crossAxisCount: crossAxisCount,
            padding: EdgeInsets.zero,
            mainAxisSpacing: spacing,
            crossAxisSpacing: spacing,
            children: client.type_() == ClientType.camera
                ? [
                    buildPermissionIcon(
                      client.audio,
                      Icons.volume_up_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id, name: "audio", enabled: enabled);
                        setState(() {
                          client.audio = enabled;
                        });
                      },
                      translate('Enable audio'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.recording,
                      Icons.videocam_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id,
                            name: "recording",
                            enabled: enabled);
                        setState(() {
                          client.recording = enabled;
                        });
                      },
                      translate('Enable recording session'),
                      canModify: canModifyPermission,
                    ),
                  ]
                : [
                    buildPermissionIcon(
                      client.keyboard,
                      Icons.keyboard,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id,
                            name: "keyboard",
                            enabled: enabled);
                        setState(() {
                          client.keyboard = enabled;
                        });
                      },
                      translate('Enable keyboard/mouse'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.clipboard,
                      Icons.assignment_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id,
                            name: "clipboard",
                            enabled: enabled);
                        setState(() {
                          client.clipboard = enabled;
                        });
                      },
                      translate('Enable clipboard'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.audio,
                      Icons.volume_up_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id, name: "audio", enabled: enabled);
                        setState(() {
                          client.audio = enabled;
                        });
                      },
                      translate('Enable audio'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.file,
                      Icons.upload_file_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id, name: "file", enabled: enabled);
                        setState(() {
                          client.file = enabled;
                        });
                      },
                      translate('Enable file copy and paste'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.restart,
                      Icons.restart_alt_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id,
                            name: "restart",
                            enabled: enabled);
                        setState(() {
                          client.restart = enabled;
                        });
                      },
                      translate('Enable remote restart'),
                      canModify: canModifyPermission,
                    ),
                    buildPermissionIcon(
                      client.recording,
                      Icons.videocam_rounded,
                      (enabled) {
                        bind.cmSwitchPermission(
                            connId: client.id,
                            name: "recording",
                            enabled: enabled);
                        setState(() {
                          client.recording = enabled;
                        });
                      },
                      translate('Enable recording session'),
                      canModify: canModifyPermission,
                    ),
                    // only windows support block input
                    if (isWindows)
                      buildPermissionIcon(
                        client.blockInput,
                        Icons.block,
                        (enabled) {
                          bind.cmSwitchPermission(
                              connId: client.id,
                              name: "block_input",
                              enabled: enabled);
                          setState(() {
                            client.blockInput = enabled;
                          });
                        },
                        translate('Enable blocking user input'),
                        canModify: canModifyPermission,
                      ),
                    if (bind.mainSupportedPrivacyModeImpls() != '[]')
                      buildPermissionIcon(
                        client.privacyMode,
                        Icons.visibility_off,
                        (enabled) {
                          bind.cmSwitchPermission(
                              connId: client.id,
                              name: "privacy_mode",
                              enabled: enabled);
                          setState(() {
                            client.privacyMode = enabled;
                          });
                        },
                        translate('Enable privacy mode'),
                        canModify: canModifyPermission,
                      )
                  ],
          ),
        ],
      ),
    );
  }
}

const double buttonBottomMargin = 8;

class _CmControlPanel extends StatelessWidget {
  final Client client;

  const _CmControlPanel({Key? key, required this.client}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    if (client.disconnected) return buildDisconnected(context);
    return client.authorized
        ? buildAuthorized(context)
        : buildUnAuthorized(context);
  }

  buildAuthorized(BuildContext context) {
    final bool canElevate = bind.cmCanElevate();
    final model = Provider.of<ServerModel>(context);
    final showElevation = canElevate &&
        model.showElevation &&
        client.type_() == ClientType.remote;
    return Column(
      mainAxisAlignment: MainAxisAlignment.end,
      children: [
        Offstage(
          offstage: !client.inVoiceCall,
          child: Row(
            children: [
              Expanded(
                child: buildButton(context,
                    color: MyTheme.accent,
                    onClick: null, onTapDown: (details) async {
                  final devicesInfo =
                      await AudioInput.getDevicesInfo(true, true);
                  if (!context.mounted ||
                      !gFFI.serverModel.isSelectedClient(client)) return;
                  List<String> devices = devicesInfo['devices'] as List<String>;
                  if (devices.isEmpty) {
                    msgBox(
                      gFFI.sessionId,
                      'custom-nocancel-info',
                      'Prompt',
                      'no_audio_input_device_tip',
                      '',
                      gFFI.dialogManager,
                    );
                    return;
                  }

                  String currentDevice = devicesInfo['current'] as String;
                  final x = details.globalPosition.dx;
                  final y = details.globalPosition.dy;
                  final position = RelativeRect.fromLTRB(x, y, x, y);
                  showMenu(
                    context: context,
                    position: position,
                    items: devices
                        .map((d) => PopupMenuItem<String>(
                              value: d,
                              height: 18,
                              padding: EdgeInsets.zero,
                              onTap: () => AudioInput.setDevice(d, true, true),
                              child: IgnorePointer(
                                  child: RadioMenuButton(
                                value: d,
                                groupValue: currentDevice,
                                onChanged: (v) {
                                  if (v != null)
                                    AudioInput.setDevice(v, true, true);
                                },
                                child: Container(
                                  child: Text(
                                    d,
                                    overflow: TextOverflow.ellipsis,
                                    maxLines: 1,
                                  ),
                                  constraints: BoxConstraints(
                                      maxWidth:
                                          kConnectionManagerWindowSizeClosedChat
                                                  .width -
                                              80),
                                ),
                              )),
                            ))
                        .toList(),
                  );
                },
                    icon: Icon(
                      Icons.call_rounded,
                      color: Colors.white,
                      size: 14,
                    ),
                    text: "Audio input",
                    textColor: Colors.white),
              ),
              Expanded(
                child: buildButton(
                  context,
                  color: Colors.red,
                  onClick: () => closeVoiceCall(),
                  icon: Icon(
                    Icons.call_end_rounded,
                    color: Colors.white,
                    size: 14,
                  ),
                  text: "Stop voice call",
                  textColor: Colors.white,
                ),
              )
            ],
          ),
        ),
        Offstage(
          offstage: !client.incomingVoiceCall,
          child: Row(
            children: [
              Expanded(
                child: buildButton(context,
                    color: MyTheme.accent,
                    onClick: () => handleVoiceCall(true),
                    icon: Icon(
                      Icons.call_rounded,
                      color: Colors.white,
                      size: 14,
                    ),
                    text: "Accept",
                    textColor: Colors.white),
              ),
              Expanded(
                child: buildButton(
                  context,
                  color: Colors.red,
                  onClick: () => handleVoiceCall(false),
                  icon: Icon(
                    Icons.phone_disabled_rounded,
                    color: Colors.white,
                    size: 14,
                  ),
                  text: "Dismiss",
                  textColor: Colors.white,
                ),
              )
            ],
          ),
        ),
        Offstage(
          offstage: !client.fromSwitch,
          child: buildButton(context,
              color: Colors.purple,
              onClick: () => handleSwitchBack(context),
              icon: Icon(Icons.reply, color: Colors.white),
              text: "Switch Sides",
              textColor: Colors.white),
        ),
        Offstage(
          offstage: !showElevation,
          child: buildButton(
            context,
            color: MyTheme.accent,
            onClick: () {
              handleElevate(context);
              unawaited(minimizeCmWindow());
            },
            icon: Icon(
              Icons.security_rounded,
              color: Colors.white,
              size: 14,
            ),
            text: 'Elevate',
            textColor: Colors.white,
          ),
        ),
        Row(
          children: [
            Expanded(
              child: buildButton(context,
                  color: const Color(0xFFC13645),
                  onClick: handleDisconnect,
                  text: 'Disconnect',
                  icon: Icon(
                    Icons.link_off_rounded,
                    color: Colors.white,
                    size: 14,
                  ),
                  textColor: Colors.white),
            ),
          ],
        )
      ],
    ).marginOnly(bottom: buttonBottomMargin);
  }

  buildDisconnected(BuildContext context) {
    return Row(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        Expanded(
            child: buildButton(context,
                color: MyTheme.accent,
                onClick: handleClose,
                text: 'Close',
                textColor: Colors.white)),
      ],
    ).marginOnly(bottom: buttonBottomMargin);
  }

  buildUnAuthorized(BuildContext context) {
    final bool canElevate = bind.cmCanElevate();
    final model = Provider.of<ServerModel>(context);
    final showElevation = canElevate &&
        model.showElevation &&
        client.type_() == ClientType.remote &&
        bind.mainGetBuildinOption(
                key: kOptionHideElevateButtonInAcceptWindow) !=
            'Y';
    final showAccept = model.canAccept && !client.declined;
    return Column(
      mainAxisAlignment: MainAxisAlignment.end,
      children: [
        Offstage(
          offstage: !showElevation || !showAccept,
          child: buildButton(context, color: Colors.green[700], onClick: () {
            if (!handleAccept(context)) return;
            handleElevate(context);
            unawaited(minimizeCmWindow());
          },
              text: 'Accept and Elevate',
              icon: Icon(
                Icons.security_rounded,
                color: Colors.white,
                size: 14,
              ),
              textColor: Colors.white,
              tooltip: 'accept_and_elevate_btn_tooltip'),
        ),
        Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            if (showAccept)
              Expanded(
                child: Column(
                  children: [
                    buildButton(
                      context,
                      color: MyTheme.accent,
                      onClick: () {
                        if (!handleAccept(context)) return;
                        unawaited(minimizeCmWindow());
                      },
                      text: 'Accept',
                      textColor: Colors.white,
                    ),
                  ],
                ),
              ),
            Expanded(
              child: buildButton(
                context,
                color: Colors.transparent,
                border: Border.all(color: Colors.grey),
                onClick: handleDisconnect,
                text: 'Cancel',
                textColor: null,
              ),
            ),
          ],
        ),
      ],
    ).marginOnly(bottom: buttonBottomMargin);
  }

  Widget buildButton(BuildContext context,
      {required Color? color,
      GestureTapCallback? onClick,
      Widget? icon,
      BoxBorder? border,
      required String text,
      required Color? textColor,
      String? tooltip,
      GestureTapDownCallback? onTapDown}) {
    assert(!(onClick == null && onTapDown == null));
    final borderRadius = BorderRadius.circular(8);
    final btn = Material(
      color: color ?? Colors.transparent,
      shape: RoundedRectangleBorder(
        side: border?.top ?? BorderSide.none,
        borderRadius: borderRadius,
      ),
      child: InkWell(
        borderRadius: borderRadius,
        // The desktop hover fill is opaque. Preserve the action color and
        // white label when a new request opens under a stationary pointer.
        hoverColor: textColor == Colors.white ? Colors.black26 : null,
        onTap: onClick == null
            ? null
            : () => checkClickTime(client, () {
                  if (context.mounted) onClick();
                }),
        onTapDown: onTapDown == null
            ? null
            : (details) => checkClickTime(client, () {
                  if (context.mounted) onTapDown(details);
                }),
        child: Container(
          constraints: const BoxConstraints(minHeight: 36),
          padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 7),
          child: Row(
            mainAxisAlignment: MainAxisAlignment.center,
            children: [
              if (icon != null) ...[icon, const SizedBox(width: 5)],
              Flexible(
                child: Text(
                  translate(text),
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                      color: textColor,
                      fontSize: 13,
                      fontWeight: FontWeight.w600),
                  textAlign: TextAlign.center,
                ),
              ),
            ],
          ),
        ),
      ),
    );
    return (tooltip != null
            ? Tooltip(
                message: translate(tooltip),
                child: btn,
              )
            : btn)
        .marginAll(4);
  }

  void handleDisconnect() {
    gFFI.serverModel.disconnectClient(client);
  }

  bool handleAccept(BuildContext context) {
    final model = Provider.of<ServerModel>(context, listen: false);
    return model.sendLoginResponse(client, true);
  }

  void handleElevate(BuildContext context) {
    final model = Provider.of<ServerModel>(context, listen: false);
    model.setShowElevation(false);
    bind.cmElevatePortable(connId: client.id);
  }

  void handleClose() async {
    await bind.cmRemoveDisconnectedConnection(connId: client.id);
    if (await bind.cmGetClientsLength() == 0) {
      windowManager.close();
    }
  }

  void handleSwitchBack(BuildContext context) {
    bind.cmSwitchBack(connId: client.id);
  }

  void handleVoiceCall(bool accept) {
    bind.cmHandleIncomingVoiceCall(id: client.id, accept: accept);
  }

  void closeVoiceCall() {
    bind.cmCloseVoiceCall(id: client.id);
  }
}

Future<void> checkClickTime(Client client, VoidCallback callback) async {
  final authorized = client.authorized;
  final disconnected = client.disconnected;
  if (!allowRemoteCMModification()) {
    final pressedAt = DateTime.now().millisecondsSinceEpoch;
    await bind.cmCheckClickTime(connId: client.id);
    await Future<void>.delayed(const Duration(milliseconds: 120));
    if (pressedAt - await bind.cmGetClickTime() <= 120) return;
  }
  // The native click check can outlive the tab, its approval or its page.
  if (!gFFI.serverModel.isSelectedClient(client) ||
      client.authorized != authorized ||
      client.disconnected != disconnected) return;
  callback();
}

bool allowRemoteCMModification() {
  return option2bool(kOptionAllowRemoteCmModification,
      bind.mainGetLocalOption(key: kOptionAllowRemoteCmModification));
}

class _FileTransferLogPage extends StatefulWidget {
  _FileTransferLogPage({Key? key}) : super(key: key);

  @override
  State<_FileTransferLogPage> createState() => __FileTransferLogPageState();
}

class __FileTransferLogPageState extends State<_FileTransferLogPage> {
  @override
  Widget build(BuildContext context) {
    return statusList();
  }

  Widget generateCard(Widget child) {
    return Container(
      decoration: BoxDecoration(
        color: Theme.of(context).cardColor,
        borderRadius: BorderRadius.all(
          Radius.circular(15.0),
        ),
      ),
      child: child,
    );
  }

  iconLabel(CmFileLog item) {
    switch (item.action) {
      case CmFileAction.none:
        return Container();
      case CmFileAction.localToRemote:
      case CmFileAction.remoteToLocal:
        return Column(
          children: [
            Transform.rotate(
              angle: item.action == CmFileAction.remoteToLocal ? 0 : pi,
              child: SvgPicture.asset(
                "assets/arrow.svg",
                colorFilter: svgColor(Theme.of(context).tabBarTheme.labelColor),
              ),
            ),
            Text(item.action == CmFileAction.remoteToLocal
                ? translate('Send')
                : translate('Receive'))
          ],
        );
      case CmFileAction.remove:
        return Column(
          children: [
            Icon(
              Icons.delete,
              color: Theme.of(context).tabBarTheme.labelColor,
            ),
            Text(translate('Delete'))
          ],
        );
      case CmFileAction.createDir:
        return Column(
          children: [
            Icon(
              Icons.create_new_folder,
              color: Theme.of(context).tabBarTheme.labelColor,
            ),
            Text(translate('Create Folder'))
          ],
        );
      case CmFileAction.rename:
        return Column(
          children: [
            Icon(
              Icons.drive_file_move_outlined,
              color: Theme.of(context).tabBarTheme.labelColor,
            ),
            Text(translate('Rename'))
          ],
        );
    }
  }

  Widget statusList() {
    return PreferredSize(
      preferredSize: const Size(200, double.infinity),
      child: Container(
          padding: const EdgeInsets.all(12.0),
          child: Obx(
            () {
              final jobTable = gFFI.cmFileModel.currentJobTable;
              statusListView(List<CmFileLog> jobs) => ListView.builder(
                    controller: ScrollController(),
                    itemBuilder: (BuildContext context, int index) {
                      final item = jobs[index];
                      return Padding(
                        padding: const EdgeInsets.only(bottom: 5),
                        child: generateCard(
                          Column(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Row(
                                crossAxisAlignment: CrossAxisAlignment.center,
                                children: [
                                  SizedBox(
                                    width: 50,
                                    child: iconLabel(item),
                                  ).paddingOnly(left: 15),
                                  const SizedBox(
                                    width: 16.0,
                                  ),
                                  Expanded(
                                    child: Column(
                                      mainAxisSize: MainAxisSize.min,
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                        Text(
                                          item.fileName,
                                        ).paddingSymmetric(vertical: 10),
                                        if (item.totalSize > 0)
                                          Text(
                                            '${translate("Total")} ${readableFileSize(item.totalSize.toDouble())}',
                                            style: TextStyle(
                                              fontSize: 12,
                                              color: MyTheme.darkGray,
                                            ),
                                          ),
                                        if (item.totalSize > 0)
                                          Offstage(
                                            offstage: item.state !=
                                                JobState.inProgress,
                                            child: Text(
                                              '${translate("Speed")} ${readableFileSize(item.speed)}/s',
                                              style: TextStyle(
                                                fontSize: 12,
                                                color: MyTheme.darkGray,
                                              ),
                                            ),
                                          ),
                                        Offstage(
                                          offstage: !(item.isTransfer() &&
                                              item.state !=
                                                  JobState.inProgress),
                                          child: Text(
                                            translate(
                                              item.display(),
                                            ),
                                            style: TextStyle(
                                              fontSize: 12,
                                              color: MyTheme.darkGray,
                                            ),
                                          ),
                                        ),
                                        if (item.totalSize > 0)
                                          Offstage(
                                            offstage: item.state !=
                                                JobState.inProgress,
                                            child: LinearPercentIndicator(
                                              padding:
                                                  EdgeInsets.only(right: 15),
                                              animateFromLastPercent: true,
                                              center: Text(
                                                '${(item.finishedSize / item.totalSize * 100).toStringAsFixed(0)}%',
                                              ),
                                              barRadius: Radius.circular(15),
                                              percent: item.finishedSize /
                                                  item.totalSize,
                                              progressColor: MyTheme.accent,
                                              backgroundColor:
                                                  Theme.of(context).hoverColor,
                                              lineHeight:
                                                  kDesktopFileTransferRowHeight,
                                            ).paddingSymmetric(vertical: 15),
                                          ),
                                      ],
                                    ),
                                  ),
                                  Row(
                                    mainAxisAlignment: MainAxisAlignment.end,
                                    children: [],
                                  ),
                                ],
                              ),
                            ],
                          ).paddingSymmetric(vertical: 10),
                        ),
                      );
                    },
                    itemCount: jobTable.length,
                  );

              return jobTable.isEmpty
                  ? generateCard(
                      Center(
                        child: Column(
                          mainAxisAlignment: MainAxisAlignment.center,
                          children: [
                            SvgPicture.asset(
                              "assets/transfer.svg",
                              colorFilter: svgColor(
                                  Theme.of(context).tabBarTheme.labelColor),
                              height: 40,
                            ).paddingOnly(bottom: 10),
                            Text(
                              translate("No transfers in progress"),
                              textAlign: TextAlign.center,
                              textScaler: TextScaler.linear(1.20),
                              style: TextStyle(
                                  color:
                                      Theme.of(context).tabBarTheme.labelColor),
                            ),
                          ],
                        ),
                      ),
                    )
                  : statusListView(jobTable);
            },
          )),
    );
  }
}
