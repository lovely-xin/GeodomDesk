import 'dart:async';

import 'package:dash_chat_2/dash_chat_2.dart';
import 'package:desktop_multi_window/desktop_multi_window.dart';
import 'package:draggable_float_widget/draggable_float_widget.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/desktop/widgets/windows_cm_window_position.dart';
import 'package:flutter_hbb/mobile/pages/home_page.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/models/state_model.dart';
import 'package:get/get.dart';
import 'package:uuid/uuid.dart';
import 'package:window_manager/window_manager.dart';
import 'package:flutter_svg/flutter_svg.dart';

import '../consts.dart';
import '../common.dart';
import '../common/widgets/overlay.dart';
import '../desktop/pages/server_page.dart' show checkClickTime;
import '../main.dart';
import 'model.dart';

class MessageKey {
  final String peerId;
  final int connId;
  bool get isOut => connId == ChatModel.clientModeID;

  MessageKey(this.peerId, this.connId);

  @override
  bool operator ==(other) {
    return other is MessageKey &&
        other.peerId == peerId &&
        other.isOut == isOut;
  }

  @override
  int get hashCode => peerId.hashCode ^ isOut.hashCode;
}

class MessageBody {
  ChatUser chatUser;
  List<ChatMessage> chatMessages;
  MessageBody(this.chatUser, this.chatMessages);

  void insert(ChatMessage cm) {
    chatMessages.insert(0, cm);
  }

  void clear() {
    chatMessages.clear();
  }
}

class ChatModel with ChangeNotifier {
  static final clientModeID = -1;

  OverlayEntry? chatIconOverlayEntry;
  OverlayEntry? chatWindowOverlayEntry;

  bool isConnManager = false;

  RxBool isWindowFocus = true.obs;
  BlockableOverlayState _blockableOverlayState = BlockableOverlayState();
  final Rx<VoiceCallStatus> _voiceCallStatus = Rx(VoiceCallStatus.notStarted);
  final RxBool _softKeyboardRequested = false.obs;
  bool _usingPhysicalChatInput = false;

  Rx<VoiceCallStatus> get voiceCallStatus => _voiceCallStatus;
  RxBool get softKeyboardRequested => _softKeyboardRequested;

  final textController = TextEditingController();
  Timer? _focusTimer;
  RxInt mobileUnreadSum = 0.obs;
  MessageKey? latestReceivedKey;

  Offset chatWindowPosition = Offset(20, 80);

  void setChatWindowPosition(Offset position) {
    chatWindowPosition = position;
    notifyListeners();
  }

  @override
  void dispose() {
    onVoiceCallClosed('');
    _focusTimer?.cancel();
    inputNode.removeListener(_updateChatInputControl);
    _restoreChatInputControl();
    inputNode.dispose();
    textController.dispose();
    super.dispose();
  }

  final ChatUser me = ChatUser(
    id: Uuid().v4().toString(),
    firstName: translate("Me"),
  );

  late final Map<MessageKey, MessageBody> _messages = {};

  MessageKey _currentKey = MessageKey('', -2); // -2 is invalid value
  late bool _isShowCMSidePage = false;

  Map<MessageKey, MessageBody> get messages => _messages;

  MessageKey get currentKey => _currentKey;

  bool get isShowCMSidePage => _isShowCMSidePage;

  void setOverlayState(BlockableOverlayState blockableOverlayState) {
    _blockableOverlayState = blockableOverlayState;

    _blockableOverlayState.addMiddleBlockedListener((v) {
      if (!v) {
        isWindowFocus.value = false;
        if (isWindowFocus.value) {
          isWindowFocus.toggle();
        }
      }
    });
  }

  final WeakReference<FFI> parent;

  late final SessionID sessionId;
  late FocusNode inputNode;

  ChatModel(this.parent) {
    sessionId = parent.target!.sessionId;
    inputNode = FocusNode(
      onKeyEvent: (_, event) {
        final enter = event.logicalKey == LogicalKeyboardKey.enter ||
            event.logicalKey == LogicalKeyboardKey.numpadEnter;
        if (!enter ||
            HardwareKeyboard.instance.isShiftPressed ||
            !textController.value.composing.isCollapsed) {
          return KeyEventResult.ignored;
        }
        if (event is! KeyDownEvent || textController.text.trim().isEmpty) {
          return KeyEventResult.handled;
        }
        final message = ChatMessage(
          text: textController.text,
          user: me,
          createdAt: DateTime.now(),
        );
        void submit() {
          send(message);
          textController.clear();
        }

        if (isConnManager) {
          checkSend(submit);
        } else {
          submit();
        }
        return KeyEventResult.handled;
      },
    );
  }

  ChatUser? get currentUser => _messages[_currentKey]?.chatUser;

  showChatIconOverlay({Offset offset = const Offset(200, 50)}) {
    if (chatIconOverlayEntry != null) {
      chatIconOverlayEntry!.remove();
    }
    // mobile check navigationBar
    final bar = navigationBarKey.currentWidget;
    if (bar != null) {
      if ((bar as BottomNavigationBar).currentIndex == 1) {
        return;
      }
    }

    final overlayState = _blockableOverlayState.state;
    if (overlayState == null) return;

    final overlay = OverlayEntry(builder: (context) {
      return DraggableFloatWidget(
        config: DraggableFloatWidgetBaseConfig(
          initPositionYInTop: false,
          initPositionYMarginBorder: 100,
          borderTopContainTopBar: true,
        ),
        child: FloatingActionButton(
          onPressed: () {
            if (chatWindowOverlayEntry == null) {
              showChatWindowOverlay();
            } else {
              hideChatWindowOverlay();
            }
          },
          backgroundColor: Theme.of(context).colorScheme.primary,
          child: SvgPicture.asset('assets/chat2.svg'),
        ),
      );
    });
    overlayState.insert(overlay);
    chatIconOverlayEntry = overlay;
  }

  hideChatIconOverlay() {
    if (chatIconOverlayEntry != null) {
      chatIconOverlayEntry!.remove();
      chatIconOverlayEntry = null;
    }
  }

  showChatWindowOverlay(
      {Offset? chatInitPos, bool requestSoftKeyboard = true}) {
    if (chatWindowOverlayEntry != null) return;
    isWindowFocus.value = true;
    _blockableOverlayState.setMiddleBlocked(true);

    final overlayState = _blockableOverlayState.state;
    if (overlayState == null) return;
    if (isMobile) {
      _softKeyboardRequested.value = requestSoftKeyboard;
      gFFI.invokeMethod("enable_soft_keyboard", true);
    }
    if (isMobile &&
        !gFFI.chatModel.currentKey.isOut && // not in remote page
        gFFI.chatModel.latestReceivedKey != null) {
      gFFI.chatModel.changeCurrentKey(gFFI.chatModel.latestReceivedKey!);
      gFFI.chatModel.mobileClearClientUnread(gFFI.chatModel.currentKey.connId);
    }
    final overlay = OverlayEntry(builder: (context) {
      return Listener(
          onPointerDown: (event) {
            _requestChatSoftKeyboard(event);
            if (!isWindowFocus.value) {
              isWindowFocus.value = true;
              _blockableOverlayState.setMiddleBlocked(true);
            }
          },
          child: DraggableChatWindow(
              position: chatInitPos ?? chatWindowPosition,
              width: 250,
              height: 350,
              chatModel: this));
    });
    overlayState.insert(overlay);
    chatWindowOverlayEntry = overlay;
    if (isMobile && !requestSoftKeyboard) {
      inputNode.addListener(_updateChatInputControl);
      _updateChatInputControl();
    }
    requestChatInputFocus();
  }

  hideChatWindowOverlay() {
    _focusTimer?.cancel();
    if (chatWindowOverlayEntry != null) {
      _blockableOverlayState.setMiddleBlocked(false);
      chatWindowOverlayEntry!.remove();
      chatWindowOverlayEntry = null;
      _softKeyboardRequested.value = false;
      inputNode.removeListener(_updateChatInputControl);
      _restoreChatInputControl();
      return;
    }
  }

  _isChatOverlayHide() =>
      ((!(isDesktop || isWebDesktop) && chatIconOverlayEntry == null) ||
          chatWindowOverlayEntry == null);

  toggleChatOverlay({Offset? chatInitPos, bool requestSoftKeyboard = true}) {
    if (_isChatOverlayHide()) {
      if (!isMobile) gFFI.invokeMethod("enable_soft_keyboard", true);
      if (!(isDesktop || isWebDesktop)) {
        showChatIconOverlay();
      }
      showChatWindowOverlay(
          chatInitPos: chatInitPos, requestSoftKeyboard: requestSoftKeyboard);
    } else {
      hideChatIconOverlay();
      hideChatWindowOverlay();
    }
  }

  hideChatOverlay() {
    if (!_isChatOverlayHide()) {
      hideChatIconOverlay();
      hideChatWindowOverlay();
    }
  }

  showChatPage(MessageKey key) async {
    if (isDesktop) {
      if (isConnManager) {
        if (!_isShowCMSidePage) {
          await toggleCMChatPage(key);
        }
      } else {
        if (_isChatOverlayHide()) {
          await toggleChatOverlay();
        }
      }
    } else {
      if (key.connId == clientModeID) {
        if (_isChatOverlayHide()) {
          await toggleChatOverlay();
        }
      }
    }
  }

  toggleCMChatPage(MessageKey key) async {
    if (gFFI.chatModel.currentKey != key ||
        gFFI.chatModel.currentKey.connId != key.connId) {
      gFFI.chatModel.changeCurrentKey(key);
    }
    await toggleCMSidePage();
  }

  toggleCMFilePage() async {
    await toggleCMSidePage();
  }

  var _togglingCMSidePage = false;

  Future<void> toggleCMSidePage() async {
    if (_togglingCMSidePage) return;
    _togglingCMSidePage = true;
    try {
      final opening = !_isShowCMSidePage;
      final client = parent.target?.serverModel.selectedClient;
      if (opening && client == null) return;
      final size = opening
          ? kConnectionManagerWindowSizeOpenChat
          : kConnectionManagerWindowSizeClosedChat;
      await windowManager.show();
      if (isWindows) {
        await setWindowsCmWindowBounds(size);
      } else {
        await windowManager.setSizeAlignment(size, Alignment.topRight);
      }
      _isShowCMSidePage = opening;
      if (opening &&
          client != null &&
          gFFI.serverModel.isSelectedClient(client)) {
        client.unreadChatMessageCount.value = 0;
        if (!client.isFileTransfer) requestChatInputFocus();
      } else {
        _focusTimer?.cancel();
      }
      notifyListeners();
    } finally {
      _togglingCMSidePage = false;
    }
  }

  // History is grouped by peer. A draft belongs only to one live connection.
  void _selectRecipient(MessageKey key) {
    if (_currentKey.peerId == key.peerId && _currentKey.connId == key.connId) {
      return;
    }
    final clients = _currentKey.connId >= 0 || key.connId >= 0
        ? parent.target?.serverModel.clients
        : null;
    final previous = clients?.firstWhereOrNull((client) =>
        client.id == _currentKey.connId &&
        client.peerId == _currentKey.peerId &&
        !client.disconnected);
    if (previous != null) {
      previous.chatDraft = textController.value.copyWith(composing: TextRange.empty);
    }
    final next = clients?.firstWhereOrNull((client) =>
        client.id == key.connId && client.peerId == key.peerId && !client.disconnected);
    _currentKey = key;
    textController.value = next?.chatDraft ?? TextEditingValue.empty;
    next?.chatDraft = null;
  }

  void forgetRecipient(int connId) {
    if (_currentKey.connId == connId) {
      _currentKey = MessageKey('', -2);
      textController.clear();
    }
  }

  changeCurrentKey(MessageKey key) {
    updateConnIdOfKey(key);
    String? peerName;
    if (key.connId == clientModeID) {
      peerName = parent.target?.ffiModel.pi.username;
    } else {
      peerName = parent.target?.serverModel.clients
          .firstWhereOrNull((client) => client.peerId == key.peerId)
          ?.name;
    }
    if (!_messages.containsKey(key)) {
      final chatUser = ChatUser(
        id: key.peerId,
        firstName: peerName,
      );
      _messages[key] = MessageBody(chatUser, []);
    } else {
      if (peerName != null && peerName.isNotEmpty) {
        _messages[key]?.chatUser.firstName = peerName;
      }
    }
    _selectRecipient(key);
    notifyListeners();
    mobileClearClientUnread(key.connId);
  }

  receive(int id, String text) async {
    final session = parent.target;
    if (session == null) {
      debugPrint("Failed to receive msg, session state is null");
      return;
    }
    if (text.isEmpty) return;
    final manager = desktopType == DesktopType.cm;
    // An approval can arrive while the native window or chat panel is opening.
    bool reviewing() => manager && session.serverModel.selectedApproval != null;
    if (manager && !reviewing()) {
      await showCmWindow();
    }
    String? peerId;
    if (id == clientModeID) {
      peerId = session.id;
    } else {
      peerId = session.serverModel.clients
          .firstWhereOrNull((e) => e.id == id)
          ?.peerId;
    }
    if (peerId == null) {
      debugPrint("Failed to receive msg, peerId is null");
      return;
    }

    final messagekey = MessageKey(peerId, id);

    // mobile: first message show overlay icon
    if (!isDesktop && chatIconOverlayEntry == null) {
      showChatIconOverlay();
    }
    // show chat page
    if (!reviewing()) await showChatPage(messagekey);
    late final ChatUser chatUser;
    if (id == clientModeID) {
      chatUser = ChatUser(
        firstName: session.ffiModel.pi.username,
        id: peerId,
      );

      if (isDesktop) {
        if (Get.isRegistered<DesktopTabController>()) {
          DesktopTabController tabController = Get.find<DesktopTabController>();
          var index = tabController.state.value.tabs
              .indexWhere((e) => e.key == session.id);
          final notSelected =
              index >= 0 && tabController.state.value.selected != index;
          // minisized: top and switch tab
          // not minisized: add count
          if (await WindowController.fromWindowId(stateGlobal.windowId)
              .isMinimized()) {
            windowOnTop(stateGlobal.windowId);
            if (notSelected) {
              tabController.jumpTo(index);
            }
          } else {
            if (notSelected) {
              UnreadChatCountState.find(peerId).value += 1;
            }
          }
        }
      }
    } else {
      final client = session.serverModel.clients
          .firstWhereOrNull((client) => client.id == id);
      if (client == null) {
        debugPrint("Failed to receive msg, client is null");
        return;
      }
      if (isDesktop) {
        if (!manager) windowOnTop(null);
        final typingElsewhere =
            inputNode.hasFocus && session.serverModel.selectedClient?.id != id;
        if (reviewing() || typingElsewhere) {
          client.unreadChatMessageCount.value += 1;
        } else {
          session.serverModel.jumpTo(id);
        }
      } else {
        if (HomePage.homeKey.currentState?.isChatPageCurrentTab != true ||
            _currentKey != messagekey) {
          client.unreadChatMessageCount.value += 1;
          mobileUpdateUnreadSum();
        }
      }
      chatUser = ChatUser(id: client.peerId, firstName: client.name);
    }
    insertMessage(messagekey,
        ChatMessage(text: text, user: chatUser, createdAt: DateTime.now()));
    if (id == clientModeID || _currentKey.peerId.isEmpty && !reviewing()) {
      // client or invalid
      _selectRecipient(messagekey);
      mobileClearClientUnread(messagekey.connId);
    }
    latestReceivedKey = messagekey;
    notifyListeners();
  }

  void checkSend(VoidCallback callback) {
    final client = parent.target?.serverModel.selectedClient;
    if (client == null ||
        client.disconnected ||
        client.id != _currentKey.connId ||
        client.peerId != _currentKey.peerId) return;
    final text = textController.text;
    checkClickTime(client, () {
      if (_currentKey.connId == client.id &&
          _currentKey.peerId == client.peerId &&
          textController.text == text) {
        callback();
      }
    });
  }

  send(ChatMessage message) {
    String trimmedText = message.text.trim();
    if (trimmedText.isEmpty) {
      return;
    }
    message.text = trimmedText;
    insertMessage(_currentKey, message);
    if (_currentKey.connId == clientModeID && parent.target != null) {
      bind.sessionSendChat(sessionId: sessionId, text: message.text);
    } else {
      bind.cmSendChat(connId: _currentKey.connId, msg: message.text);
    }

    notifyListeners();
    inputNode.requestFocus();
  }

  insertMessage(MessageKey key, ChatMessage message) {
    updateConnIdOfKey(key);
    if (!_messages.containsKey(key)) {
      _messages[key] = MessageBody(message.user, []);
    }
    _messages[key]?.insert(message);
  }

  updateConnIdOfKey(MessageKey key) {
    if (_messages.keys
            .toList()
            .firstWhereOrNull((e) => e == key && e.connId != key.connId) !=
        null) {
      final value = _messages.remove(key);
      if (value != null) {
        _messages[key] = value;
      }
    }
    // A second connection from the same peer can be added in the background.
    // Keep the draft addressed to the visible tab until selection changes.
    if (isConnManager &&
        parent.target?.serverModel.selectedClient?.id != key.connId) {
      return;
    }
    if (_currentKey == key || _currentKey.peerId.isEmpty) {
      _selectRecipient(key);
    }
  }

  void mobileUpdateUnreadSum() {
    if (!isMobile) return;
    var sum = 0;
    parent.target?.serverModel.clients
        .map((e) => sum += e.unreadChatMessageCount.value)
        .toList();
    Future.delayed(Duration.zero, () {
      mobileUnreadSum.value = sum;
    });
  }

  void mobileClearClientUnread(int id) {
    if (!isMobile) return;
    final client = parent.target?.serverModel.clients
        .firstWhereOrNull((client) => client.id == id);
    if (client != null) {
      Future.delayed(Duration.zero, () {
        client.unreadChatMessageCount.value = 0;
        mobileUpdateUnreadSum();
      });
    }
  }

  close() {
    hideChatIconOverlay();
    hideChatWindowOverlay();
    notifyListeners();
  }

  void resetClientMode(String nextPeerId) {
    _messages.removeWhere((key, _) => key.isOut && key.peerId != nextPeerId);
    if (_currentKey.isOut && _currentKey.peerId != nextPeerId) {
      _currentKey = MessageKey('', -2);
      textController.clear();
    }
  }

  void requestChatInputFocus() {
    _focusTimer?.cancel();
    _focusTimer = Timer(const Duration(milliseconds: 100), () {
      if (inputNode.hasListeners && inputNode.canRequestFocus) {
        inputNode.requestFocus();
      }
    });
  }

  void _requestChatSoftKeyboard(PointerDownEvent event) {
    if (!isMobile || _softKeyboardRequested.value) return;
    inputNode.context?.visitAncestorElements((element) {
      if (element.widget is! TextField) return true;
      final box = element.findRenderObject();
      if (box is! RenderBox) return false;
      final bounds = box.localToGlobal(Offset.zero) & box.size;
      if (!bounds.contains(event.position)) return false;
      _softKeyboardRequested.value = true;
      _restoreChatInputControl();
      // Reconnect so the platform receives the keyboard type instead of none.
      inputNode.unfocus(disposition: UnfocusDisposition.previouslyFocusedChild);
      scheduleMicrotask(() {
        if (chatWindowOverlayEntry != null && _softKeyboardRequested.value) {
          inputNode.requestFocus();
        }
      });
      return false;
    });
  }

  void _updateChatInputControl() {
    final physicalChatFocused = chatWindowOverlayEntry != null &&
        inputNode.hasFocus &&
        !_softKeyboardRequested.value;
    if (!physicalChatFocused) {
      _restoreChatInputControl();
      return;
    }
    if (_usingPhysicalChatInput) return;
    _usingPhysicalChatInput = true;
    // Keep the platform text-input connection for physical editing, without IME UI.
    TextInput.setInputControl(null);
  }

  void _restoreChatInputControl() {
    if (!_usingPhysicalChatInput) return;
    _usingPhysicalChatInput = false;
    TextInput.restorePlatformInputControl();
  }

  void onVoiceCallWaiting() {
    _voiceCallStatus.value = VoiceCallStatus.waitingForResponse;
  }

  String? _captureId;

  Future<void> onVoiceCallStarted() async {
    if (_voiceCallStatus.value == VoiceCallStatus.connected) return;
    _voiceCallStatus.value = VoiceCallStatus.connected;
    if (!isAndroid) return;
    final captureId = const Uuid().v4();
    _captureId = captureId;
    final started = await parent.target
        ?.invokeMethodWithResult<bool>('on_voice_call_started', captureId);
    if (started != true && _captureId == captureId) {
      _captureId = null;
      closeVoiceCall();
    }
  }

  void onVoiceCallClosed(String reason) {
    _voiceCallStatus.value = VoiceCallStatus.notStarted;
    final captureId = _captureId;
    _captureId = null;
    if (captureId != null) {
      parent.target?.invokeMethod('on_voice_call_closed', captureId);
    }
  }

  void onVoiceCallIncoming() {
    if (isConnManager) {
      _voiceCallStatus.value = VoiceCallStatus.incoming;
    }
  }

  void closeVoiceCall() {
    bind.sessionCloseVoiceCall(sessionId: sessionId);
  }
}

enum VoiceCallStatus {
  notStarted,
  waitingForResponse,
  connected,
  // Connection manager only.
  incoming
}
