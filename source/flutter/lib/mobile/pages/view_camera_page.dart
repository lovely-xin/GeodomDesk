import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/common/widgets/toolbar.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/mobile/remote_session.dart';
import 'package:flutter_hbb/mobile/widgets/remote_orientation.dart';
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_keyboard_visibility/flutter_keyboard_visibility.dart';
import 'package:flutter_svg/svg.dart';
import 'package:get/get.dart';
import 'package:provider/provider.dart';

import '../../common.dart';
import '../../common/widgets/overlay.dart';
import '../../common/widgets/dialog.dart';
import '../../common/widgets/remote_input.dart';
import '../../models/model.dart';
import '../../models/platform_model.dart';
import '../../utils/image.dart';

void _disableAndroidSoftKeyboard() {
  if (isAndroid) gFFI.invokeMethod("enable_soft_keyboard", false);
}

class ViewCameraPage extends StatefulWidget {
  ViewCameraPage(
      {Key? key,
      required this.id,
      this.loginMethod = '',
      this.password,
      this.isSharedPassword,
      this.forceRelay})
      : super(key: key);

  final String id;
  final String loginMethod;
  final String? password;
  final bool? isSharedPassword;
  final bool? forceRelay;

  @override
  State<ViewCameraPage> createState() => _ViewCameraPageState(id);
}

class _ViewCameraPageState extends State<ViewCameraPage>
    with WidgetsBindingObserver {
  bool _showBar = !isWebDesktop;
  final _orientation = RemoteOrientation();
  late final int _sessionEpoch;
  bool get _ownsSession => _sessionEpoch == gFFI.sessionEpoch;
  double _viewInsetsBottom = 0;
  final _uniqueKey = UniqueKey();
  Timer? _timerDidChangeMetrics;

  final _blockableOverlayState = BlockableOverlayState();

  final keyboardVisibilityController = KeyboardVisibilityController();
  SessionID get sessionId => gFFI.sessionId;

  _ViewCameraPageState(String id) {
    initSharedStates(id);
    gFFI.chatModel.voiceCallStatus.value = VoiceCallStatus.notStarted;
  }

  @override
  void initState() {
    super.initState();
    gFFI.ffiModel.updateEventListener(sessionId, widget.id);
    gFFI.start(
      widget.id,
      isViewCamera: true,
      loginMethod: widget.loginMethod,
      password: widget.password,
      isSharedPassword: widget.isSharedPassword,
      forceRelay: widget.forceRelay,
    );
    _sessionEpoch = gFFI.sessionEpoch;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_ownsSession) return;
      SystemChrome.setEnabledSystemUIMode(SystemUiMode.manual, overlays: []);
      gFFI.dialogManager
          .showLoading(translate('Connecting...'),
              onCancel: gFFI.dialogManager.sessionCancel());
    });
    WakelockManager.enable(_uniqueKey);
    gFFI.inputModel.listenToMouse(true);
    gFFI.qualityMonitorModel.checkShowQualityMonitor(sessionId);
    gFFI.chatModel
        .changeCurrentKey(MessageKey(widget.id, ChatModel.clientModeID));
    _blockableOverlayState.applyFfi(gFFI);
    gFFI.imageModel.addCallbackOnFirstImage((String peerId) {
      if (!mounted || !_ownsSession) return;
      gFFI.recordingModel
          .updateStatus(bind.sessionGetIsRecording(sessionId: gFFI.sessionId));
      if (gFFI.recordingModel.start) {
        showToast(translate('Automatically record outgoing sessions'));
      }
      if (!keyboardVisibilityController.isVisible) {
        _disableAndroidSoftKeyboard();
      }
    });
    WidgetsBinding.instance.addObserver(this);
  }

  @override
  void dispose() {
    _orientation.dispose();
    _timerDidChangeMetrics?.cancel();
    WidgetsBinding.instance.removeObserver(this);
    unawaited(closeMobileRemote(widget.id, _uniqueKey, _sessionEpoch));
    super.dispose();
  }

  @override
  void didChangeMetrics() {
    if (!mounted || !_ownsSession || gFFI.closed) return;
    _timerDidChangeMetrics?.cancel();
    // If the soft keyboard is visible and the canvas has been changed(panned or scaled)
    // Don't try reset the view style and focus the cursor.
    if (gFFI.cursorModel.lastKeyboardIsVisible &&
        gFFI.canvasModel.isMobileCanvasChanged) {
      return;
    }

    final newBottom =
        MediaQueryData.fromView(View.of(context)).viewInsets.bottom;
    final active = gFFI.dialogManager.sessionGuard(sameAttempt: true);
    _timerDidChangeMetrics = Timer(Duration(milliseconds: 100), () {
      if (!mounted || !active()) return;
      // We need this comparison because popping up the floating action will also trigger `didChangeMetrics()`.
      if (newBottom != _viewInsetsBottom) {
        gFFI.canvasModel.mobileFocusCanvasCursor();
        _viewInsetsBottom = newBottom;
      }
    });
  }

  Widget emptyOverlay(Color bgColor) => BlockableOverlay(
        /// the Overlay key will be set with _blockableOverlayState in BlockableOverlay
        /// see override build() in [BlockableOverlay]
        state: _blockableOverlayState,
        underlying: Container(
          color: bgColor,
        ),
      );

  Widget _bottomWidget() => (_showBar && gFFI.ffiModel.pi.displays.isNotEmpty
      ? getBottomAppBar()
      : Offstage());

  @override
  Widget build(BuildContext context) {
    return WillPopScope(
      onWillPop: () async {
        clientClose(sessionId, gFFI);
        return false;
      },
      child: Scaffold(
        floatingActionButton: _showBar
            ? null
            : FloatingActionButton(
                mini: true,
                backgroundColor: MyTheme.accent,
                onPressed: () => setState(() => _showBar = true),
                child: const Icon(Icons.expand_less, color: Colors.white),
              ),
        bottomNavigationBar: Obx(() => Stack(
              alignment: Alignment.bottomCenter,
              children: [
                gFFI.ffiModel.pi.isSet.isTrue &&
                        gFFI.ffiModel.waitForFirstImage.isTrue
                    ? emptyOverlay(MyTheme.canvasColor)
                    : const Offstage(),
                _bottomWidget(),
                gFFI.ffiModel.pi.isSet.isFalse
                    ? emptyOverlay(MyTheme.canvasColor)
                    : Offstage(),
              ],
            )),
        body: cameraViewport(Overlay(
          initialEntries: [
            OverlayEntry(builder: (context) {
              return Container(
                color: kColorCanvas,
                child: SafeArea(
                  child: OrientationBuilder(builder: (ctx, orientation) {
                    _orientation.update(orientation, () {
                      if (!mounted || !_ownsSession || gFFI.closed) return;
                      gFFI.canvasModel.updateViewStyle();
                    });
                    return Container(
                      color: MyTheme.canvasColor,
                      child: RawTouchGestureDetectorRegion(
                        ffi: gFFI,
                        isCamera: true,
                        child: getBodyForMobile(),
                      ),
                    );
                  }),
                ),
              );
            })
          ],
        )),
      ),
    );
  }

  Widget cameraViewport(Widget child) {
    return CameraRawPointerMouseRegion(
      inputModel: gFFI.inputModel,
      child: child,
    );
  }

  Widget getBottomAppBar() {
    return MobileSessionBar(
      onDisconnect: () => clientClose(sessionId, gFFI),
      actions: [
        if (bind.mainGetBuildinOption(key: kOptionHideToolbarDisplaySettings) !=
            'Y')
          IconButton(
            color: Colors.white,
            tooltip: translate('Display Settings'),
            icon: const Icon(Icons.tv),
            onPressed: () {
              if (!_ownsSession || gFFI.closed) return;
              showOptions(context, widget.id, gFFI.dialogManager);
            },
          ),
        if (!isWeb)
          futureBuilder(
            future: gFFI.invokeMethod("get_value", "KEY_IS_SUPPORT_VOICE_CALL"),
            hasData: (isSupportVoiceCall) => IconButton(
              color: Colors.white,
              tooltip: translate('Chat'),
              icon: isAndroid && isSupportVoiceCall
                  ? SvgPicture.asset('assets/chat.svg',
                      colorFilter:
                          const ColorFilter.mode(Colors.white, BlendMode.srcIn))
                  : const Icon(Icons.message),
              onPressed: () => isAndroid && isSupportVoiceCall
                  ? showChatOptions(widget.id)
                  : onPressedTextChat(widget.id),
            ),
          ),
        IconButton(
          color: Colors.white,
          tooltip: translate('More'),
          icon: const Icon(Icons.more_vert),
          onPressed: showActions,
        ),
      ],
      collapse: Obx(() => IconButton(
            color: Colors.white,
            tooltip: translate('Collapse toolbar'),
            icon: const Icon(Icons.expand_more),
            onPressed: gFFI.ffiModel.waitForFirstImage.isTrue
                ? null
                : () => setState(() => _showBar = false),
          )),
    );
  }

  Widget getBodyForMobile() {
    return Container(
      color: MyTheme.canvasColor,
      child: Stack(children: [
        SizedBox.expand(
          child: IgnorePointer(
            child: RepaintBoundary(child: ImagePaint()),
          ),
        ),
        QualityMonitor(gFFI.qualityMonitorModel),
      ]),
    );
  }

  Future<void> showActions() async {
    if (!mounted || !_ownsSession || gFFI.closed) return;
    final active = gFFI.dialogManager.sessionGuard(sameAttempt: true);
    final menus = toolbarControls(context, widget.id, gFFI);
    if (menus.isEmpty) return;
    final height = MediaQuery.sizeOf(context).height;
    final index = await showMenu<int>(
      context: context,
      position: RelativeRect.fromLTRB(120, height, 120, height),
      items: [
        for (final entry in menus.asMap().entries)
          PopupMenuItem(value: entry.key, child: entry.value.getChild()),
      ],
    );
    if (index != null && mounted && active()) {
      menus[index].onPressed?.call();
    }
  }

  onPressedTextChat(String id) {
    if (!mounted || !_ownsSession || gFFI.closed) return;
    gFFI.chatModel.changeCurrentKey(MessageKey(id, ChatModel.clientModeID));
    gFFI.chatModel.toggleChatOverlay();
  }

  showChatOptions(String id) async {
    if (!mounted || !_ownsSession || gFFI.closed) return;
    final active = gFFI.dialogManager.sessionGuard(sameAttempt: true);
    onPressVoiceCall() => bind.sessionRequestVoiceCall(sessionId: sessionId);
    onPressEndVoiceCall() => bind.sessionCloseVoiceCall(sessionId: sessionId);

    makeTextMenu(String label, Widget icon, VoidCallback onPressed,
            {TextStyle? labelStyle}) =>
        TTextMenu(
          child: Text(translate(label), style: labelStyle),
          trailingIcon: Transform.scale(
            scale: (isDesktop || isWebDesktop) ? 0.8 : 1,
            child: IgnorePointer(
              child: IconButton(
                onPressed: null,
                icon: icon,
              ),
            ),
          ),
          onPressed: onPressed,
        );

    final isInVoice = [
      VoiceCallStatus.waitingForResponse,
      VoiceCallStatus.connected
    ].contains(gFFI.chatModel.voiceCallStatus.value);
    if (!isInVoice &&
        bind.mainGetBuildinOption(key: kOptionHideToolbarVoiceCall) == 'Y') {
      onPressedTextChat(id);
      return;
    }
    final menus = [
      makeTextMenu('Text chat', Icon(Icons.message, color: MyTheme.accent),
          () => onPressedTextChat(widget.id)),
      isInVoice
          ? makeTextMenu(
              'End voice call',
              SvgPicture.asset(
                'assets/call_wait.svg',
                colorFilter:
                    ColorFilter.mode(Colors.redAccent, BlendMode.srcIn),
              ),
              onPressEndVoiceCall,
              labelStyle: TextStyle(color: Colors.redAccent))
          : makeTextMenu(
              'Voice call',
              SvgPicture.asset(
                'assets/call_wait.svg',
                colorFilter: ColorFilter.mode(MyTheme.accent, BlendMode.srcIn),
              ),
              onPressVoiceCall),
    ];

    final menuItems = menus
        .asMap()
        .entries
        .map((e) => PopupMenuItem<int>(child: e.value.getChild(), value: e.key))
        .toList();
    Future.delayed(Duration.zero, () async {
      if (!mounted || !active()) return;
      final size = MediaQuery.of(context).size;
      final x = 120.0;
      final y = size.height;
      var index = await showMenu(
        context: context,
        position: RelativeRect.fromLTRB(x, y, x, y),
        items: menuItems,
        elevation: 8,
      );
      if (index != null && index < menus.length && mounted && active()) {
        menus[index].onPressed?.call();
      }
    });
  }
}

class ImagePaint extends StatelessWidget {
  @override
  Widget build(BuildContext context) {
    final m = Provider.of<ImageModel>(context, listen: false);
    final c = Provider.of<CanvasModel>(context);
    var s = c.scale;
    final adjust = c.getAdjustY();
    return CustomPaint(
      painter: ImagePainter(
          frames: m,
          x: c.x / s,
          y: (c.y + adjust) / s,
          scale: s,
          devicePixelRatio: MediaQuery.devicePixelRatioOf(context)),
    );
  }
}

void showOptions(
    BuildContext context, String id, OverlayDialogManager dialogManager) async {
  final active = dialogManager.sessionGuard(sameAttempt: true);
  var displays = <Widget>[];
  final pi = gFFI.ffiModel.pi;
  final image = gFFI.ffiModel.getConnectionImageText();
  if (image != null) {
    displays.add(Padding(padding: const EdgeInsets.only(top: 8), child: image));
  }
  if (pi.displays.length > 1 && pi.currentDisplay != kAllDisplayValue) {
    final cur = pi.currentDisplay;
    final children = <Widget>[];
    final isDarkTheme = MyTheme.currentThemeMode() == ThemeMode.dark;
    final numColorSelected = Colors.white;
    final numColorUnselected = isDarkTheme ? Colors.grey : Colors.black87;
    // We can't use `Theme.of(context).primaryColor` here, the color is:
    // - light theme: 0xff2196f3 (Colors.blue)
    // - dark theme: 0xff212121 (the canvas color?)
    final numBgSelected =
        Theme.of(context).colorScheme.primary.withOpacity(0.6);
    for (var i = 0; i < pi.displays.length; ++i) {
      children.add(InkWell(
          onTap: () {
            if (i == cur || !active()) return;
            openMonitorInTheSameTab(i, gFFI, pi);
            gFFI.dialogManager.dismissAll();
          },
          child: Ink(
              width: 40,
              height: 40,
              decoration: BoxDecoration(
                  border: Border.all(color: Theme.of(context).hintColor),
                  borderRadius: BorderRadius.circular(2),
                  color: i == cur ? numBgSelected : null),
              child: Center(
                  child: Text((i + 1).toString(),
                      style: TextStyle(
                          color:
                              i == cur ? numColorSelected : numColorUnselected,
                          fontWeight: FontWeight.bold))))));
    }
    displays.add(Padding(
        padding: const EdgeInsets.only(top: 8),
        child: Wrap(
          alignment: WrapAlignment.center,
          spacing: 8,
          children: children,
        )));
  }
  if (displays.isNotEmpty) {
    displays.add(const Divider(color: MyTheme.border));
  }

  List<TRadioMenu<String>> viewStyleRadios =
      await toolbarViewStyle(context, id, gFFI);
  if (!context.mounted || !active()) return;
  List<TRadioMenu<String>> imageQualityRadios =
      await toolbarImageQuality(context, id, gFFI);
  if (!context.mounted || !active()) return;
  List<TRadioMenu<String>> codecRadios = await toolbarCodec(context, id, gFFI);
  if (!context.mounted || !active()) return;
  List<TToggleMenu> displayToggles =
      await toolbarDisplayToggle(context, id, gFFI);
  if (!context.mounted || !active()) return;

  dialogManager.show((setState, close, context) {
    var viewStyle =
        (viewStyleRadios.isNotEmpty ? viewStyleRadios[0].groupValue : '').obs;
    var imageQuality =
        (imageQualityRadios.isNotEmpty ? imageQualityRadios[0].groupValue : '')
            .obs;
    var codec = (codecRadios.isNotEmpty ? codecRadios[0].groupValue : '').obs;
    final radios = [
      for (var e in viewStyleRadios)
        Obx(() => getRadio<String>(
            e.child,
            e.value,
            viewStyle.value,
            e.onChanged != null
                ? (v) {
                    e.onChanged?.call(v);
                    if (v != null) viewStyle.value = v;
                  }
                : null)),
      const Divider(color: MyTheme.border),
      for (var e in imageQualityRadios)
        Obx(() => getRadio<String>(
            e.child,
            e.value,
            imageQuality.value,
            e.onChanged != null
                ? (v) {
                    e.onChanged?.call(v);
                    if (v != null) imageQuality.value = v;
                  }
                : null)),
      const Divider(color: MyTheme.border),
      for (var e in codecRadios)
        Obx(() => getRadio<String>(
            e.child,
            e.value,
            codec.value,
            e.onChanged != null
                ? (v) {
                    e.onChanged?.call(v);
                    if (v != null) codec.value = v;
                  }
                : null)),
      if (codecRadios.isNotEmpty) const Divider(color: MyTheme.border),
    ];

    final rxToggleValues = displayToggles.map((e) => e.value.obs).toList();
    final displayTogglesList = displayToggles
        .asMap()
        .entries
        .map((e) => Obx(() => CheckboxListTile(
            contentPadding: EdgeInsets.zero,
            visualDensity: VisualDensity.compact,
            value: rxToggleValues[e.key].value,
            onChanged: e.value.onChanged != null
                ? (v) {
                    e.value.onChanged?.call(v);
                    if (v != null) rxToggleValues[e.key].value = v;
                  }
                : null,
            title: e.value.child)))
        .toList();
    final toggles = [
      ...displayTogglesList,
    ];

    return CustomAlertDialog(
      content: Column(
          mainAxisSize: MainAxisSize.min,
          children: displays + radios + toggles),
    );
  }, clickMaskDismiss: true, backDismiss: true).then((value) {
    if (context.mounted && active()) _disableAndroidSoftKeyboard();
  });
}
