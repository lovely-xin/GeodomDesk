// main window right pane

import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common/widgets/connection_page_title.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/desktop/widgets/popup_menu.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:get/get.dart';
import 'package:window_manager/window_manager.dart';

import '../../common.dart';
import '../../common/formatter/id_formatter.dart';
import '../../common/widgets/peer_tab_page.dart';
import '../../common/widgets/autocomplete.dart';
import '../../models/platform_model.dart';
import '../../desktop/widgets/material_mod_popup_menu.dart' as mod_menu;

class OnlineStatusWidget extends StatelessWidget {
  const OnlineStatusWidget({super.key});

  RxBool get _svcStopped => Get.find<RxBool>(tag: 'stop-service');

  double get em => 14.0;
  double? get height => bind.isIncomingOnly() ? null : em * 3;

  @override
  Widget build(BuildContext context) {
    final isIncomingOnly = bind.isIncomingOnly();
    startServiceWidget() => Offstage(
          offstage: !_svcStopped.value,
          child: InkWell(
                  onTap: () async {
                    await start_service(true);
                  },
                  child: Text(translate("Start service"),
                      style: TextStyle(
                          decoration: TextDecoration.underline, fontSize: em)))
              .marginOnly(left: em),
        );

    basicWidget() => Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: [
            Container(
              height: 8,
              width: 8,
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(4),
                color: _svcStopped.value ||
                        stateGlobal.svcStatus.value == SvcStatus.connecting
                    ? kColorWarn
                    : (stateGlobal.svcStatus.value == SvcStatus.ready
                        ? Color.fromARGB(255, 50, 190, 166)
                        : Color.fromARGB(255, 224, 79, 95)),
              ),
            ).marginSymmetric(horizontal: em),
            Flexible(child: _buildConnStatusMsg()),
            if (!isIncomingOnly) startServiceWidget(),
          ],
        );

    return Container(
      height: height,
      child: Obx(() => isIncomingOnly
          ? Column(
              children: [
                basicWidget(),
                Align(
                        child: startServiceWidget(),
                        alignment: Alignment.centerLeft)
                    .marginOnly(top: 2.0, left: 22.0),
              ],
            )
          : basicWidget()),
    ).paddingOnly(right: isIncomingOnly ? 8 : 0);
  }

  Widget _buildConnStatusMsg() {
    return Text(
      _svcStopped.value
          ? translate("Service is not running")
          : stateGlobal.svcStatus.value == SvcStatus.connecting
              ? translate("connecting_status")
              : stateGlobal.svcStatus.value == SvcStatus.notReady
                  ? translate("not_ready_status")
                  : translate('Ready'),
      style: TextStyle(fontSize: em),
      maxLines: bind.isIncomingOnly() ? null : 2,
      overflow: TextOverflow.ellipsis,
    );
  }
}

/// Connection page for connecting to a remote peer.
class ConnectionPage extends StatefulWidget {
  const ConnectionPage({Key? key}) : super(key: key);

  @override
  State<ConnectionPage> createState() => _ConnectionPageState();
}

/// State for the connection page.
class _ConnectionPageState extends State<ConnectionPage> with WindowListener {
  final _idController = RemoteIdController();
  bool isWindowMinimized = false;

  final _menuOpen = false.obs;

  @override
  void initState() {
    super.initState();
    _idController.init();
    Get.put<IDTextEditingController>(_idController);
    windowManager.addListener(this);
  }

  @override
  void dispose() {
    _idController.dispose();
    windowManager.removeListener(this);

    if (Get.isRegistered<IDTextEditingController>()) {
      Get.delete<IDTextEditingController>();
    }

    super.dispose();
  }

  @override
  void onWindowEvent(String eventName) {
    super.onWindowEvent(eventName);
    if (eventName == 'minimize') {
      isWindowMinimized = true;
    } else if (eventName == 'maximize' || eventName == 'restore') {
      if (isWindowMinimized && isWindows) {
        // windows can't update when minimized.
        Get.forceAppUpdate();
      }
      isWindowMinimized = false;
    }
  }

  @override
  void onWindowEnterFullScreen() {
    // Remove edge border by setting the value to zero.
    stateGlobal.resizeEdgeSize.value = 0;
  }

  @override
  void onWindowLeaveFullScreen() {
    // Restore edge border to default edge size.
    stateGlobal.resizeEdgeSize.value = stateGlobal.isMaximized.isTrue
        ? kMaximizeEdgeSize
        : windowResizeEdgeSize;
  }

  @override
  void onWindowClose() {
    super.onWindowClose();
    bind.mainOnMainWindowClose();
  }

  @override
  Widget build(BuildContext context) {
    final isOutgoingOnly = bind.isOutgoingOnly();
    return Column(
      children: [
        Expanded(
          child: Padding(
            padding: const EdgeInsetsDirectional.only(start: 16),
            child:
                Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Padding(
                padding: const EdgeInsetsDirectional.fromSTEB(0, 20, 16, 18),
                child: _buildRemoteIDTextField(context),
              ),
              const Divider(height: 1, endIndent: 12),
              const SizedBox(height: 12),
              const Expanded(child: PeerTabPage()),
            ]),
          ),
        ),
        if (!isOutgoingOnly) const Divider(height: 1),
        if (!isOutgoingOnly) const OnlineStatusWidget()
      ],
    );
  }

  /// Callback for the connect button.
  /// Connects to the selected peer.
  void onConnect(
      {bool isFileTransfer = false,
      bool isViewCamera = false,
      bool isTerminal = false,
      bool isTcpTunneling = false}) {
    final id = _idController.id;
    if (id.isEmpty) return;
    connect(context, id,
        isFileTransfer: isFileTransfer,
        isViewCamera: isViewCamera,
        isTerminal: isTerminal,
        isTcpTunneling: isTcpTunneling);
  }

  MenuEntrySubMenu<String> _requestApprovalMenu(BuildContext context) {
    MenuEntryButton<String> action(String title,
            {bool isFileTransfer = false,
            bool isViewCamera = false,
            bool isTerminal = false,
            bool isTcpTunneling = false}) =>
        MenuEntryButton<String>(
          childBuilder: (style) => Text(translate(title), style: style),
          proc: () => connect(context, _idController.id,
              loginMethod: 'request-approval',
              isFileTransfer: isFileTransfer,
              isViewCamera: isViewCamera,
              isTerminal: isTerminal,
              isTcpTunneling: isTcpTunneling),
          padding: EdgeInsets.symmetric(horizontal: kDesktopMenuPadding.left),
          dismissOnClicked: true,
        );

    return MenuEntrySubMenu<String>(
      text: translate('Request approval'),
      dismissParentOnCanceled: true,
      padding: EdgeInsets.symmetric(horizontal: kDesktopMenuPadding.left),
      arrowScale: MenuConfig.iconScale,
      entries: [
        action('Connect'),
        action('Transfer file', isFileTransfer: true),
        if (!isViewCameraMenuHidden())
          action('View camera', isViewCamera: true),
        if (!isTerminalMenuHidden())
          action('${translate('Terminal')} (beta)', isTerminal: true),
        if (isDesktop && !isTcpTunnelingMenuHidden())
          action('TCP tunneling', isTcpTunneling: true),
      ],
    );
  }

  Widget _buildRemoteIDTextField(BuildContext context) {
    final theme = Theme.of(context);
    final height =
        max(46.0, MediaQuery.textScalerOf(context).scale(20) * 1.35 + 16);
    final field = SizedBox(
      height: height,
      child: Theme(
        data: theme.copyWith(visualDensity: VisualDensity.standard),
        child: RemoteIdAutocomplete(
          controller: _idController,
          fieldViewBuilder: (context, controller, focusNode, _) {
            return TextField(
              autocorrect: false,
              enableSuggestions: false,
              maxLines: 1,
              keyboardType: TextInputType.visiblePassword,
              focusNode: focusNode,
              controller: controller,
              style: const TextStyle(
                  fontFamily: 'WorkSans', fontSize: 20, height: 1.25),
              cursorColor: MyTheme.accent,
              textAlignVertical: TextAlignVertical.center,
              decoration: InputDecoration(
                hintText: translate('Enter Remote ID'),
                isDense: true,
                suffixIconConstraints:
                    BoxConstraints.tightFor(width: 38, height: height),
                suffixIcon: ValueListenableBuilder<TextEditingValue>(
                  valueListenable: controller,
                  builder: (context, value, _) => value.text.isEmpty
                      ? const SizedBox.shrink()
                      : IconButton(
                          tooltip: translate('Clear'),
                          padding: EdgeInsets.zero,
                          icon: const Icon(Icons.close_rounded, size: 18),
                          onPressed: () {
                            controller.clear();
                            focusNode.requestFocus();
                          },
                        ),
                ),
                hintStyle: theme.textTheme.bodyMedium?.copyWith(
                    color: theme.colorScheme.onSurface.withOpacity(.6)),
                contentPadding:
                    const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
                filled: true,
                fillColor: theme.scaffoldBackgroundColor,
                enabledBorder: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(8),
                  borderSide: BorderSide(
                      color: theme.colorScheme.onSurface.withOpacity(.32)),
                ),
                focusedBorder: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(8),
                  borderSide:
                      const BorderSide(color: MyTheme.accent, width: 1.5),
                ),
              ),
              onSubmitted: (_) {
                if (!_idController.selectHighlighted()) onConnect();
              },
            ).workaroundFreezeLinuxMint();
          },
        ),
      ),
    );
    final actions = ValueListenableBuilder<TextEditingValue>(
      valueListenable: _idController,
      builder: (context, value, _) {
        final enabled = trimID(value.text).isNotEmpty;
        return SizedBox(
          height: height,
          child: Material(
            color: enabled
                ? const Color(0xff0866d6)
                : theme.colorScheme.onSurface.withOpacity(.10),
            shape:
                RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
            clipBehavior: Clip.antiAlias,
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Expanded(
                child: TextButton(
                  style: TextButton.styleFrom(
                    foregroundColor: Colors.white,
                    padding: const EdgeInsets.symmetric(horizontal: 20),
                    minimumSize: Size(90, height),
                    shape: const RoundedRectangleBorder(),
                  ),
                  onPressed: enabled ? () => onConnect() : null,
                  child: Text(translate('Connect'),
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontWeight: FontWeight.w600)),
                ),
              ),
              const VerticalDivider(
                  width: 1, indent: 10, endIndent: 10, color: Colors.white38),
              Builder(
                builder: (buttonContext) => Obx(() => IconButton(
                      tooltip: translate('More'),
                      color: Colors.white,
                      padding: EdgeInsets.zero,
                      constraints:
                          BoxConstraints.tightFor(width: 40, height: height),
                      onPressed: enabled
                          ? () => _showConnectionMenu(buttonContext)
                          : null,
                      icon: Icon(_menuOpen.value
                          ? Icons.keyboard_arrow_up_rounded
                          : Icons.keyboard_arrow_down_rounded),
                    )),
              ),
            ]),
          ),
        );
      },
    );
    return ConstrainedBox(
      constraints: const BoxConstraints(maxWidth: 650),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          getConnectionPageTitle(context, false),
          const SizedBox(height: 12),
          LayoutBuilder(builder: (context, constraints) {
            if (constraints.maxWidth < 380) {
              return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [field, const SizedBox(height: 8), actions]);
            }
            return Row(children: [
              Expanded(child: field),
              const SizedBox(width: 12),
              ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 174),
                  child: IntrinsicWidth(child: actions)),
            ]);
          }),
        ],
      ),
    );
  }

  Future<void> _showConnectionMenu(BuildContext buttonContext) async {
    if (_menuOpen.value) return;
    final box = buttonContext.findRenderObject() as RenderBox;
    final overlay =
        Overlay.of(buttonContext).context.findRenderObject() as RenderBox;
    final position =
        box.localToGlobal(Offset(0, box.size.height + 4), ancestor: overlay);
    _menuOpen.value = true;
    try {
      await mod_menu.showMenu(
        context: context,
        position: RelativeRect.fromRect(
            position & Size(box.size.width, 0), Offset.zero & overlay.size),
        items: [
          ('Transfer file', () => onConnect(isFileTransfer: true)),
          if (!isViewCameraMenuHidden())
            ('View camera', () => onConnect(isViewCamera: true)),
          if (!isTerminalMenuHidden())
            (
              '${translate('Terminal')} (beta)',
              () => onConnect(isTerminal: true)
            ),
          if (isDesktop && !isTcpTunnelingMenuHidden())
            ('TCP tunneling', () => onConnect(isTcpTunneling: true)),
        ]
            .map<MenuEntryBase<String>>((e) => MenuEntryButton<String>(
                  childBuilder: (style) => Text(translate(e.$1), style: style),
                  proc: () => e.$2(),
                  padding: EdgeInsets.symmetric(
                      horizontal: kDesktopMenuPadding.left),
                  dismissOnClicked: true,
                ))
            .followedBy([
              MenuEntryDivider<String>(),
              _requestApprovalMenu(context),
            ])
            .expand((entry) => entry.build(
                context,
                const MenuConfig(
                  commonColor: CustomPopupMenuTheme.commonColor,
                  height: CustomPopupMenuTheme.height,
                  dividerHeight: CustomPopupMenuTheme.dividerHeight,
                )))
            .toList(),
        elevation: 8,
      );
    } finally {
      _menuOpen.value = false;
    }
  }
}
