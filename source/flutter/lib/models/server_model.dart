import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/main.dart';
import 'package:flutter_hbb/mobile/pages/settings_page.dart';
import 'package:flutter_hbb/models/chat_model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';
import 'package:window_manager/window_manager.dart';

import '../common.dart';
import '../common/formatter/id_formatter.dart';
import '../desktop/pages/server_page.dart' as desktop;
import '../desktop/widgets/tabbar_widget.dart';
import '../mobile/pages/server_page.dart';
import '../mobile/widgets/android_file_transfer_setup.dart';
import '../utils/android_documents.dart';
import 'cm_attention.dart';
import 'cm_file_model.dart';
import 'model.dart';
import 'state_model.dart';

const kLoginDialogTag = "LOGIN";

const kUseTemporaryPassword = "use-temporary-password";
const kUsePermanentPassword = "use-permanent-password";
const kUseBothPasswords = "use-both-passwords";

const androidAudioCapture = (minSdk: 30, requirement: 'Android 11+');

class ServerModel with ChangeNotifier {
  bool _isStart = false;
  bool _stoppingService = false;
  bool _mediaOk = false;
  bool _inputOk = false;
  bool _audioOk = false;
  bool _fileOk = false;
  bool _clipboardOk = false;
  bool _showElevation = false;
  bool hideCm = false;
  int _connectStatus = 0; // Rendezvous Server status
  String _verificationMethod = "";
  String _temporaryPasswordLength = "";
  bool _allowNumericOneTimePassword = false;
  String _approveMode = "";
  int _zeroClientLengthCounter = 0;
  Timer? _statusTimer;
  bool _refreshing = false;
  bool _disposed = false;
  bool _approvalModeReady = false;
  int _approvalRevision = 0;
  bool _savingApproval = false;
  bool get canAccept =>
      _approvalModeReady &&
      !_savingApproval &&
      (_approveMode.isEmpty ||
          _approveMode == 'click' ||
          _approveMode == 'password-click');

  void _invalidateApproval() {
    if (_disposed || !_approvalModeReady) return;
    _approvalModeReady = false;
    notifyListeners();
  }

  bool _passwordReady = false;
  bool get canCopyPassword => _passwordReady;
  bool get canCopyId =>
      _serverId.text.isNotEmpty && _serverId.text != _emptyIdShow;

  late String _emptyIdShow;
  late final IDTextEditingController _serverId;
  final _serverPasswd =
      TextEditingController(text: translate("Generating ..."));

  final tabController = DesktopTabController(tabType: DesktopTabType.cm);

  final List<Client> _clients = [];

  Timer? cmHiddenTimer;
  final _cmAttention = CmAttention(terminalInTaskbar: isWindows);
  bool _cmWindowReady = false;
  bool _cmOpenRequested = false;
  int _clientRevision = 0;

  final _wakelockKey = UniqueKey();

  bool get isStart => _isStart;

  bool get mediaOk => _mediaOk;

  bool get inputOk => _inputOk;

  bool get supportsAudioCapture => androidVersion >= androidAudioCapture.minSdk;

  bool get audioOk => _audioOk;

  bool get fileOk => _fileOk;

  bool get clipboardOk => _clipboardOk;

  bool get showElevation => _showElevation;

  int get connectStatus => _connectStatus;

  String get verificationMethod {
    final index = [
      kUseTemporaryPassword,
      kUsePermanentPassword,
      kUseBothPasswords
    ].indexOf(_verificationMethod);
    if (index < 0) {
      return kUseBothPasswords;
    }
    return _verificationMethod;
  }

  String get approveMode => _approveMode;

  setVerificationMethod(String method) async {
    await bind.mainSetOption(key: kOptionVerificationMethod, value: method);
    /*
    if (method != kUsePermanentPassword) {
      await bind.mainSetOption(
          key: 'allow-hide-cm', value: bool2option('allow-hide-cm', false));
    }
    */
  }

  String get temporaryPasswordLength {
    final lengthIndex = ["6", "8", "10"].indexOf(_temporaryPasswordLength);
    if (lengthIndex < 0) {
      return "6";
    }
    return _temporaryPasswordLength;
  }

  setTemporaryPasswordLength(String length) async {
    await bind.mainSetOption(key: "temporary-password-length", value: length);
  }

  Future<void> setApproveMode(String mode) async {
    if (_savingApproval || _disposed) return;
    _savingApproval = true;
    _approvalRevision++;
    _invalidateApproval();
    try {
      await bind.mainSetOption(key: kOptionApproveMode, value: mode);
    } catch (_) {
      if (!_disposed) showToast(translate('Failed'));
    } finally {
      _savingApproval = false;
      _approvalRevision++;
    }
    if (!_disposed) await updatePasswordModel();
  }

  bool get allowNumericOneTimePassword => _allowNumericOneTimePassword;
  switchAllowNumericOneTimePassword() async {
    await mainSetBoolOption(
        kOptionAllowNumericOneTimePassword, !_allowNumericOneTimePassword);
  }

  TextEditingController get serverId => _serverId;

  TextEditingController get serverPasswd => _serverPasswd;

  List<Client> get clients => _clients;

  final controller = ScrollController();

  WeakReference<FFI> parent;

  ServerModel(this.parent) {
    _emptyIdShow = translate("Generating ...");
    _serverId = IDTextEditingController(text: _emptyIdShow);

    // Initial keyboard status is off on iOS; Android syncs it from InputService natively.
    if (isIOS) {
      bind.mainSetOption(key: kOptionEnableKeyboard, value: 'N');
    }
  }

  // Started by the main window and the connection manager only. A new remote
  // tab must not create a permanent poller or read local one-time passwords.
  void startPolling() {
    if (_statusTimer != null || _disposed) return;
    _statusTimer = Timer.periodic(
        const Duration(milliseconds: 500), (_) => _refreshStatus());
    unawaited(_refreshStatus(initial: true));
  }

  Future<void> _refreshStatus({bool initial = false}) async {
    if (_refreshing || _statusTimer == null) return;
    _refreshing = true;
    try {
      if (initial && !await bind.optionSynced()) return;
      if (desktopType == DesktopType.cm) {
        await _refreshManager();
        return;
      }
      final status =
          jsonDecode(await bind.mainGetConnectStatus()) as Map<String, dynamic>;
      if (_statusTimer == null) return;
      final statusNum = status['status_num'] as int;
      if (isDesktop) {
        stateGlobal.svcStatus.value = switch (statusNum) {
          0 => SvcStatus.connecting,
          1 => SvcStatus.ready,
          _ => SvcStatus.notReady,
        };
        final count = status['video_conn_count'];
        if (count is int) stateGlobal.videoConnCount.value = count;
      }
      if (statusNum != _connectStatus) {
        _connectStatus = statusNum;
        notifyListeners();
      }
      if (!isDesktop || !bind.isOutgoingOnly()) await updatePasswordModel();
    } catch (error) {
      _invalidateApproval();
      debugPrint('Service status refresh failed: ${error.runtimeType}');
    } finally {
      _refreshing = false;
    }
  }

  Future<void> _refreshManager() async {
    final mode = await bind.mainGetOption(key: kOptionApproveMode);
    if (_statusTimer == null) return;
    if (!_approvalModeReady || _approveMode != mode) {
      _approveMode = mode;
      _approvalModeReady = true;
      notifyListeners();
    }
    final revision = _clientRevision;
    final snapshot = await bind.cmCheckClientsLength(length: _clients.length);
    if (_disposed || revision != _clientRevision) return;
    if (snapshot != null) _applySnapshot(snapshot);
    if (_cmWindowReady && _clients.isEmpty) {
      if (_zeroClientLengthCounter++ == 12) await windowManager.close();
    } else {
      _zeroClientLengthCounter = 0;
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _statusTimer?.cancel();
    _statusTimer = null;
    _cancelCmMinimize();
    _serverId.dispose();
    _serverPasswd.dispose();
    super.dispose();
  }

  Future<void> checkAndroidPermission() async {
    if (!supportsAudioCapture ||
        !await AndroidPermissionManager.check(kRecordAudio)) {
      _audioOk = false;
      bind.mainSetOption(key: kOptionEnableAudio, value: "N");
    } else {
      final audioOption = await bind.mainGetOption(key: kOptionEnableAudio);
      _audioOk = audioOption != 'N';
    }

    // Android file transfer is confined to app-specific storage. Files enter
    // and leave the workspace through Android's system document picker.
    final fileOption = await bind.mainGetOption(key: kOptionEnableFileTransfer);
    _fileOk = fileOption != 'N';

    // clipboard
    final clipOption = await bind.mainGetOption(key: kOptionEnableClipboard);
    _clipboardOk = clipOption != 'N';

    if (!_disposed) notifyListeners();
  }

  Future<void> updatePasswordModel() async {
    if (_savingApproval || _disposed) return;
    final revision = ++_approvalRevision;
    try {
      await _readPasswordModel(revision);
    } catch (error) {
      if (revision == _approvalRevision) _invalidateApproval();
      debugPrint('Cannot refresh approval mode: ${error.runtimeType}');
    }
  }

  Future<void> _readPasswordModel(int revision) async {
    var update = false;
    final temporaryPassword = await bind.mainGetTemporaryPassword();
    final verificationMethod =
        await bind.mainGetOption(key: kOptionVerificationMethod);
    final temporaryPasswordLength =
        await bind.mainGetOption(key: "temporary-password-length");
    final approveMode = await bind.mainGetOption(key: kOptionApproveMode);
    final numericOneTimePassword =
        await mainGetBoolOption(kOptionAllowNumericOneTimePassword);
    final stopped = await mainGetBoolOption(kOptionStopService);
    if (_disposed || revision != _approvalRevision) return;
    if (!_approvalModeReady || _approveMode != approveMode) {
      _approveMode = approveMode;
      _approvalModeReady = true;
      update = true;
    }
    final showPassword = !stopped &&
        verificationMethod != kUsePermanentPassword &&
        _approveMode != 'click';
    _passwordReady = showPassword && temporaryPassword.isNotEmpty;
    final displayed = !showPassword
        ? '-'
        : _passwordReady
            ? temporaryPassword
            : translate('Generating ...');
    if (_serverPasswd.text != displayed) {
      _serverPasswd.text = displayed;
      update = true;
    }
    if (_verificationMethod != verificationMethod) {
      _verificationMethod = verificationMethod;
      update = true;
    }
    if (_temporaryPasswordLength != temporaryPasswordLength) {
      if (_temporaryPasswordLength.isNotEmpty) {
        bind.mainUpdateTemporaryPassword();
      }
      _temporaryPasswordLength = temporaryPasswordLength;
      update = true;
    }
    if (_allowNumericOneTimePassword != numericOneTimePassword) {
      _allowNumericOneTimePassword = numericOneTimePassword;
      update = true;
    }
    if (update) {
      notifyListeners();
    }
  }

  Future<void> toggleAudio() async {
    if (!supportsAudioCapture || _disposed) return;
    if (clients.any((c) => !c.disconnected)) {
      await showClientsMayNotBeChangedAlert(parent.target);
    }
    if (!_audioOk && !await AndroidPermissionManager.check(kRecordAudio)) {
      final res = await AndroidPermissionManager.request(kRecordAudio);
      if (!res) {
        showToast(translate('Failed'));
        return;
      }
    }

    if (_disposed) return;
    _audioOk = !_audioOk;
    bind.mainSetOption(
        key: kOptionEnableAudio, value: _audioOk ? defaultOptionYes : 'N');
    notifyListeners();
  }

  toggleFile() async {
    if (clients.any((c) => !c.disconnected)) {
      await showClientsMayNotBeChangedAlert(parent.target);
    }
    _fileOk = !_fileOk;
    bind.mainSetOption(
        key: kOptionEnableFileTransfer,
        value: _fileOk ? defaultOptionYes : 'N');
    notifyListeners();
  }

  toggleClipboard() async {
    _clipboardOk = !clipboardOk;
    bind.mainSetOption(
        key: kOptionEnableClipboard,
        value: clipboardOk ? defaultOptionYes : 'N');
    notifyListeners();
  }

  toggleInput() async {
    if (clients.any((c) => !c.disconnected)) {
      await showClientsMayNotBeChangedAlert(parent.target);
    }
    if (_inputOk) {
      parent.target?.invokeMethod("stop_input");
      bind.mainSetOption(key: kOptionEnableKeyboard, value: 'N');
    } else {
      if (parent.target != null) {
        /// the result of toggle-on depends on user actions in the settings page.
        /// The accessibility settings report the result via [updateAndroidState].
        showInputWarnAlert(parent.target!);
      }
    }
  }

  Future<bool> checkRequestNotificationPermission() async {
    debugPrint("androidVersion $androidVersion");
    if (androidVersion < 33) {
      return true;
    }
    if (await AndroidPermissionManager.check(kAndroid13Notification)) {
      debugPrint("notification permission already granted");
      return true;
    }
    var res = await AndroidPermissionManager.request(kAndroid13Notification);
    debugPrint("notification permission request result: $res");
    return res;
  }

  Future<bool> checkFloatingWindowPermission() async {
    debugPrint("androidVersion $androidVersion");
    if (androidVersion < 23) {
      return false;
    }
    if (await AndroidPermissionManager.check(kSystemAlertWindow)) {
      debugPrint("alert window permission already granted");
      return true;
    }
    var res = await AndroidPermissionManager.request(kSystemAlertWindow);
    debugPrint("alert window permission request result: $res");
    return res;
  }

  Future<void> confirmStopService() async {
    if (!_isStart || _disposed) return;
    if (await _confirmServiceChange('android_stop_service_tip') &&
        _isStart &&
        !_disposed) {
      await stopService();
    }
  }

  Future<void> requestScreenCapture() async {
    if (_disposed || _mediaOk || _stoppingService) return;
    if (_isStart) {
      // Android can revoke projection while file transfers are still active.
      final sent = await parent.target?.invokeMethod('request_screen_capture');
      if (sent != true && _isStart) {
        showScreenCaptureError();
      }
      return;
    }
    if (isAndroid) {
      try {
        await AndroidDocuments.requireLogFolder();
        await showAndroidFileTransferSetup(gFFI);
      } catch (_) {
        debugPrint('Folder setup failed; continuing service startup');
      }
    }
    await checkRequestNotificationPermission();
    if (bind.mainGetLocalOption(key: kOptionDisableFloatingWindow) != 'Y') {
      await checkFloatingWindowPermission();
    }
    if (_disposed || _isStart || _stoppingService) return;
    if (await _confirmServiceChange('android_service_will_start_tip') &&
        !_disposed &&
        !_isStart &&
        !_stoppingService) {
      // Android starts the host after consent and reports the service state.
      await parent.target?.invokeMethod('init_service');
    }
  }

  void showScreenCaptureError() {
    if (!_disposed && !_mediaOk && !_stoppingService) {
      showToast('${translate("Screen Capture")} · ${translate("Failed")}');
    }
  }

  Future<bool> _confirmServiceChange(String message) async {
    final confirmed = await parent.target?.dialogManager
        .show<bool>((setState, close, context) {
      submit() => close(true);
      return CustomAlertDialog(
        title: Row(children: [
          const Icon(Icons.warning_amber_sharp,
              color: Colors.redAccent, size: 28),
          const SizedBox(width: 10),
          Flexible(child: Text(translate('Warning'))),
        ]),
        content: Text(translate(message)),
        actions: [
          dialogButton('Cancel', onPressed: close, isOutline: true),
          dialogButton('OK', onPressed: submit),
        ],
        onSubmit: submit,
        onCancel: close,
      );
    });
    return confirmed == true;
  }

  void attachService() {
    if (_isStart || _disposed || _stoppingService) return;
    _isStart = true;
    final ffi = parent.target;
    ffi?.ffiModel.updateEventListener(ffi.sessionId, '');
    updateClientState();
    if (isAndroid) androidUpdatekeepScreenOn();
    notifyListeners();
  }

  Future<void> stopService() async {
    if (_disposed || _stoppingService) return;
    _stoppingService = true;
    _isStart = false;
    _mediaOk = false;
    final ffi = parent.target;
    var stopped = false;
    try {
      // A stale client must not prevent capture or signaling from stopping.
      await Future.wait<void>([
        closeAll(),
        if (ffi != null)
          ffi.invokeMethod('stop_service').then((ok) {
            stopped = ok;
          }),
        bind.mainStopService(),
      ]);
    } catch (error) {
      debugPrint('Could not stop sharing: ${error.runtimeType}');
      stopped = false;
    } finally {
      _stoppingService = false;
      WakelockManager.disable(_wakelockKey);
    }
    if (_disposed) return;
    notifyListeners();
    if (!stopped) {
      showToast('${translate("Stop service")} · ${translate("Failed")}');
      ffi?.invokeMethod('check_service');
      updateClientState();
    }
  }

  fetchID() async {
    final id = await bind.mainGetMyId();
    final display = id.isEmpty ? _emptyIdShow : formatID(id);
    if (!_disposed && display != _serverId.text) {
      final reloadRecent =
          parent.target?.recentPeersModel.updateLocalDevice(id) ?? false;
      final reloadFavorites =
          parent.target?.favoritePeersModel.updateLocalDevice(id) ?? false;
      _serverId.text = display;
      notifyListeners();
      if (reloadRecent) await bind.mainLoadRecentPeers();
      if (reloadFavorites) await bind.mainLoadFavPeers();
    }
  }

  void updateAndroidState(String name, bool value, {bool? running}) {
    if (_disposed) return;
    switch (name) {
      case "media":
        // Old hosts only report whether capture is available.
        final active = running ?? (_isStart || value);
        if (_stoppingService || (_isStart == active && _mediaOk == value)) {
          return;
        }
        _mediaOk = active && value;
        if (active && !_isStart) {
          attachService();
          return;
        }
        if (!active) {
          _isStart = false;
          WakelockManager.disable(_wakelockKey);
        }
        break;
      case "input":
        if (_inputOk == value) return;
        bind.mainSetOption(
            key: kOptionEnableKeyboard, value: value ? defaultOptionYes : 'N');
        _inputOk = value;
        break;
      default:
        return;
    }
    notifyListeners();
  }

  Future<void> updateClientState() async {
    if (isTest) return;
    final revision = _clientRevision;
    final snapshot = await bind.cmGetClientsState();
    if (_disposed || revision != _clientRevision) return;
    _applySnapshot(snapshot);
  }

  void _applySnapshot(String snapshot) {
    final List<Client> incoming;
    try {
      incoming = decodeClientSnapshot(snapshot);
    } catch (error) {
      debugPrint('Invalid connection list: ${error.runtimeType}');
      return;
    }

    _clientRevision++;
    final oldClientLength = _clients.length;
    final wasApproving = selectedApproval != null;
    final selected = tabController.state.value.selected;
    final selectedKey = selected >= 0 && selected < tabController.length
        ? tabController.state.value.tabs[selected].key
        : null;
    // The native collection is a map. Keep the relative order of live tabs,
    // appending newly discovered connections without moving a user's target.
    final pending = {for (final client in incoming) client.id: client};
    final ordered = <Client>[];
    for (final previous in _clients) {
      final client = pending.remove(previous.id);
      if (client == null ||
          client.disconnected ||
          !client._continues(previous)) {
        parent.target?.chatModel.forgetRecipient(previous.id);
        parent.target?.dialogManager
            .dismissByTag(getLoginDialogTag(previous.id));
      } else if (!previous.authorized && client.authorized ||
          previous.incomingVoiceCall &&
              previous.voiceRequestId != client.voiceRequestId) {
        parent.target?.dialogManager
            .dismissByTag(getLoginDialogTag(previous.id));
      }
      if (client == null) continue;
      if (client._continues(previous)) {
        client._resumeSession(previous);
      } else {
        _cmAttention.forget(previous.id);
      }
      ordered.add(client);
    }
    _clients
      ..clear()
      ..addAll(ordered)
      ..addAll(pending.values);
    tabController.clear();
    for (final client in _clients) {
      _addTab(client, select: false);
    }
    if (selectedKey != null) {
      tabController.jumpToByKey(selectedKey);
      if (wasApproving && selectedApproval == null) focusNextApproval();
    }
    _updateCmAttention();
    notifyListeners();
    if (isAndroid && _clients.length != oldClientLength) {
      androidUpdatekeepScreenOn();
    }
  }

  void addConnection(Map<String, dynamic> evt) {
    try {
      final client = Client.fromJson(jsonDecode(evt["client"]));
      _clientRevision++;
      final index = _clients.indexWhere((other) => other.id == client.id);
      if (client.authorized ||
          index >= 0 && !client._continues(_clients[index])) {
        parent.target?.dialogManager.dismissByTag(getLoginDialogTag(client.id));
      }
      if (index < 0) {
        _clients.add(client);
        _addTab(client);
      } else {
        final previous = _clients[index];
        if (client._continues(previous)) {
          // Privacy rollbacks reuse the connection event. Keep the active
          // tab, its elapsed time and the operator's other permission changes.
          previous.privacyMode = client.privacyMode;
          if (previous.authorized != client.authorized) {
            final wasApproving = identical(selectedApproval, previous);
            previous.authorized = client.authorized;
            if (wasApproving) focusNextApproval();
            _updateCmAttention();
          }
          notifyListeners();
          return;
        }
        // An ID may be reused after a disconnect. Replace the complete card,
        // so callbacks from the earlier approval cannot target the new peer.
        _cmAttention.forget(client.id);
        parent.target?.chatModel.forgetRecipient(client.id);
        _clients[index] = client;
        if (isDesktop) {
          tabController.state.update((state) {
            state!.tabs[index] = _clientTab(client);
          });
        }
        _updateChatKey(client);
      }
      for (var i = _clients.length - 1; i >= 0; i--) {
        final previous = _clients[i];
        if (previous.disconnected && previous.peerId == client.peerId) {
          _clients.removeAt(i);
          tabController.remove(i);
        }
      }
      _updateCmAttention();
      scrollToBottom();
      notifyListeners();
      if (isAndroid && !client.authorized) showLoginDialog(client);
      if (isAndroid) androidUpdatekeepScreenOn();
    } catch (e) {
      debugPrint("Failed to call loginRequest,error:$e");
    }
  }

  TabInfo _clientTab(Client client) => TabInfo(
        key: client.id.toString(),
        label:
            client.name.trim().isEmpty ? formatID(client.peerId) : client.name,
        closable: false,
        onTap: () {},
        page: desktop.buildConnectionCard(client),
      );

  void _addTab(Client client, {bool? select}) {
    tabController.add(_clientTab(client),
        select: select ?? _cmAttention.selectOnArrival(_cmConnection(client)));
    _updateChatKey(client);
  }

  void _updateChatKey(Client client) {
    parent.target?.chatModel
        .updateConnIdOfKey(MessageKey(client.peerId, client.id));
  }

  void cmWindowReady() {
    _cmWindowReady = true;
    _updateCmAttention();
  }

  Future<void> openCmWindow() async {
    _cmOpenRequested = true;
    _cancelCmMinimize();
    await updateClientState();
    _updateCmAttention();
  }

  void _cancelCmMinimize() {
    cmHiddenTimer?.cancel();
    cmHiddenTimer = null;
  }

  CmConnectionState _cmConnection(Client client) => (
        id: client.id,
        authorized: client.authorized,
        kind: switch (client.type_()) {
          ClientType.portForward => CmSessionKind.tunnel,
          ClientType.terminal => CmSessionKind.terminal,
          _ => CmSessionKind.interactive,
        },
        disconnected: client.disconnected || client.declined,
      );

  Iterable<CmConnectionState> get _cmConnections => _clients.map(_cmConnection);

  bool needsFocus(CmAttentionRequest request) =>
      _cmAttention.stillNeedsFocus(request, _cmConnections);

  Client? get selectedClient {
    final selected = tabController.state.value.selected;
    if (_disposed || selected < 0 || selected >= _clients.length) return null;
    return _clients[selected];
  }

  bool isSelectedClient(Client client) => identical(selectedClient, client);

  Client? get selectedApproval {
    if (desktopType != DesktopType.cm) return null;
    final client = selectedClient;
    if (client == null) return null;
    final level = _cmAttention.presentation(_cmConnection(client));
    return level == CmAttentionLevel.approval ? client : null;
  }

  Size get closedManagerSize =>
      _clients.isNotEmpty && _clients.every((client) => client.isTerminal)
          ? Size(kConnectionManagerWindowSizeClosedChat.width, 284)
          : kConnectionManagerWindowSizeClosedChat;

  int? get taskbarTerminalId => _cmAttention.taskbarTarget(_cmConnections);
  int? get _pendingApprovalId => _cmAttention.pendingApproval(_cmConnections);

  bool focusNextApproval() {
    final pending = _pendingApprovalId;
    if (pending == null) return false;
    jumpTo(pending);
    return true;
  }

  bool get hasOnlyAuthorizedTunnels =>
      hasOnlyAuthorizedCmTunnels(_cmConnections);

  Future<void> dismissCmWindow() {
    _cancelCmMinimize();
    return hideCmWindow();
  }

  void _updateCmAttention() {
    if (desktopType != DesktopType.cm || !_cmWindowReady) return;
    final attention = _cmAttention.update(_cmConnections);
    final clientId = attention.clientId;
    if (_cmOpenRequested) {
      _cmOpenRequested = false;
      _cancelCmMinimize();
      focusNextApproval();
      unawaited(showCmWindow());
      return;
    }
    if (_clients.isEmpty) {
      _cancelCmMinimize();
      unawaited(hideCmWindow());
      return;
    }
    if (hideCm || clientId == null) return;
    if (attention.level == CmAttentionLevel.taskbar) {
      // Keep the current tab, any outstanding approval and the user's focus.
      unawaited(showCmWindow(request: attention));
      return;
    }

    _cancelCmMinimize();
    jumpTo(clientId);
    unawaited(showCmWindow(request: attention));
    if (attention.level == CmAttentionLevel.connection &&
        _pendingApprovalId == null) {
      cmHiddenTimer = Timer(const Duration(seconds: 3), () {
        cmHiddenTimer = null;
        unawaited(minimizeCmWindow());
      });
    }
  }

  void showLoginDialog(Client client) {
    _showClientDialog(
      client,
      client.connectionLabel,
      'Do you accept?',
      'android_new_connection_tip',
    );
  }

  bool _hasVoiceRequest(Client client) =>
      !_disposed &&
      _clients.contains(client) &&
      client.authorized &&
      !client.disconnected &&
      !client.declined &&
      client.incomingVoiceCall &&
      !client.inVoiceCall;

  bool canAnswerVoiceCall(Client client) =>
      _hasVoiceRequest(client) && client.audio && (!isAndroid || audioOk);

  bool handleVoiceCall(Client client, String requestId, bool accept) {
    if (requestId != client.voiceRequestId ||
        !_hasVoiceRequest(client) ||
        accept && !canAnswerVoiceCall(client)) {
      return false;
    }
    _clientRevision++;
    client.voiceRequestId = null;
    bind.cmHandleIncomingVoiceCall(
        id: client.id, requestId: requestId, accept: accept);
    notifyListeners();
    return true;
  }

  void showVoiceCallDialog(Client client) {
    final requestId = client.voiceRequestId;
    if (requestId == null) return;
    _showClientDialog(
      client,
      'Voice call',
      'Do you accept?',
      'android_new_voice_call_tip',
      voiceRequestId: requestId,
    );
  }

  void _showClientDialog(
      Client client, String title, String contentTitle, String content,
      {String? voiceRequestId}) {
    final dialogs = parent.target?.dialogManager;
    final tag = getLoginDialogTag(client.id);
    dialogs?.dismissByTag(tag);
    dialogs?.show((setState, close, context) {
      // A session can survive a snapshot and receive multiple invitations.
      // Keep the original request across dialog rebuilds and delayed actions.
      final current = _clients.firstWhereOrNull((item) =>
          identical(item._clock, client._clock) &&
          (voiceRequestId == null || item.voiceRequestId == voiceRequestId));
      final allow = current != null &&
          (voiceRequestId != null
              ? canAnswerVoiceCall(current)
              : canAccept &&
                  !current.disconnected &&
                  !current.authorized &&
                  !current.declined);
      void respond(bool accept) {
        if (current == null || accept && !allow) return;
        final sent = voiceRequestId != null
            ? handleVoiceCall(current, voiceRequestId, accept)
            : sendLoginResponse(current, accept);
        if (sent) close();
      }

      return CustomAlertDialog(
        title: Row(children: [
          Expanded(child: Text(translate(title))),
          IconButton(onPressed: close, icon: const Icon(Icons.close))
        ]),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(translate(contentTitle)),
            ClientInfo(current ?? client),
            Text(translate(content),
                style: Theme.of(context).textTheme.bodyMedium),
          ],
        ),
        actions: [
          dialogButton("Dismiss",
              onPressed: () => respond(false), isOutline: true),
          if (allow) dialogButton("Accept", onPressed: () => respond(true)),
        ],
        onSubmit: allow ? () => respond(true) : null,
        onCancel: () => respond(false),
      );
    }, tag: tag, refresh: this);
  }

  scrollToBottom() {
    if (isDesktop) return;
    Future.delayed(Duration(milliseconds: 200), () {
      if (_disposed || !controller.hasClients) return;
      controller.animateTo(controller.position.maxScrollExtent,
          duration: Duration(milliseconds: 200),
          curve: Curves.fastLinearToSlowEaseIn);
    });
  }

  void disconnectClient(Client client) {
    if (!isSelectedClient(client) || client.disconnected) return;
    if (!client.authorized && !client.declined) {
      // Retain the card until native close is acknowledged. A late click or
      // in-flight snapshot must not grant access after a local cancellation.
      client._declined = true;
      _clientRevision++;
      focusNextApproval();
      notifyListeners();
    }
    bind.cmCloseConnection(connId: client.id);
  }

  bool sendLoginResponse(Client client, bool res) {
    final manager = desktopType == DesktopType.cm;
    if (_disposed ||
        client.disconnected ||
        client.declined ||
        client.authorized ||
        (manager ? !isSelectedClient(client) : !_clients.contains(client)) ||
        (res && !canAccept)) {
      return false;
    }
    _clientRevision++;
    if (res) {
      bind.cmLoginRes(connId: client.id, res: res);
      parent.target?.invokeMethod("cancel_notification", client.id);
      client.authorized = true;
      _updateCmAttention();
      notifyListeners();
    } else {
      bind.cmLoginRes(connId: client.id, res: res);
      parent.target?.invokeMethod("cancel_notification", client.id);
      final index = _clients.indexOf(client);
      parent.target?.chatModel.forgetRecipient(client.id);
      _clients.remove(client);
      tabController.remove(index);
      if (desktopType == DesktopType.cm) focusNextApproval();
      _updateCmAttention();
      notifyListeners();
      if (isAndroid) androidUpdatekeepScreenOn();
    }
    return true;
  }

  void onClientRemove(Map<String, dynamic> evt) {
    try {
      final id = int.parse(evt['id'] as String);
      final close = (evt['close'] as String) == 'true';
      _clientRevision++;
      if (_clients.any((c) => c.id == id)) {
        final index = _clients.indexWhere((client) => client.id == id);
        if (index >= 0) {
          final wasApproving = desktopType == DesktopType.cm &&
              !_clients[index].authorized &&
              index == tabController.state.value.selected;
          parent.target?.chatModel.forgetRecipient(id);
          _clients[index].chatDraft = null;
          if (close) {
            _clients.removeAt(index);
            tabController.remove(index);
          } else {
            _clients[index].disconnected = true;
          }
          if (wasApproving) focusNextApproval();
        }
        parent.target?.dialogManager.dismissByTag(getLoginDialogTag(id));
        parent.target?.invokeMethod("cancel_notification", id);
      }
      _updateCmAttention();
      if (isAndroid) androidUpdatekeepScreenOn();
      notifyListeners();
    } catch (e) {
      debugPrint("onClientRemove failed,error:$e");
    }
  }

  /// `byOperator` false means the CM's window went away rather than a person asking for the
  /// peers to go. The sessions end either way; only the close reason differs, and with it
  /// whether the peer is allowed to reconnect. See `ipc::Data::CmWindowClosed`.
  Future<void> closeAll({bool byOperator = true}) async {
    await Future.wait(_clients.map((client) => byOperator
        ? bind.cmCloseConnection(connId: client.id)
        : bind.cmCloseConnectionWindow(connId: client.id)));
    _clientRevision++;
    for (final client in _clients) {
      parent.target?.chatModel.forgetRecipient(client.id);
    }
    _clients.clear();
    tabController.clear();
    _cancelCmMinimize();
    _cmAttention.update(const []);
    if (isAndroid) androidUpdatekeepScreenOn();
  }

  void jumpTo(int id) {
    final index = _clients.indexWhere((client) => client.id == id);
    tabController.jumpTo(index);
  }

  void setShowElevation(bool show) {
    if (_showElevation != show) {
      _showElevation = show;
      notifyListeners();
    }
  }

  void updateVoiceCallState(Map<String, dynamic> evt) {
    try {
      final client = Client.fromJson(jsonDecode(evt["client"]));
      final index = _clients.indexWhere((element) => element.id == client.id);
      if (index != -1) {
        final current = _clients[index];
        if (current.peerId != client.peerId ||
            current.disconnected ||
            !current.authorized) return;
        _clientRevision++;
        final requestId = client.voiceRequestId;
        current.inVoiceCall = client.inVoiceCall;
        current.voiceRequestId = requestId;
        if (requestId == null && isAndroid) {
          parent.target?.dialogManager
              .dismissByTag(getLoginDialogTag(client.id));
        }
        if (requestId != null) {
          if (isAndroid) {
            showVoiceCallDialog(current);
          } else {
            Future.delayed(Duration.zero, () {
              if (_hasVoiceRequest(current) &&
                  current.voiceRequestId == requestId) {
                windowOnTop(null);
              }
            });
          }
        }
        notifyListeners();
      }
    } catch (e) {
      debugPrint("updateVoiceCallState failed: $e");
    }
  }

  void androidUpdatekeepScreenOn() async {
    if (!isAndroid) return;
    var floatingWindowDisabled =
        bind.mainGetLocalOption(key: kOptionDisableFloatingWindow) == "Y" ||
            !await AndroidPermissionManager.check(kSystemAlertWindow);
    final keepScreenOn = floatingWindowDisabled
        ? KeepScreenOn.never
        : optionToKeepScreenOn(
            bind.mainGetLocalOption(key: kOptionKeepScreenOn));
    final on = ((keepScreenOn == KeepScreenOn.serviceOn) && _isStart) ||
        (keepScreenOn == KeepScreenOn.duringControlled &&
            _clients.any((e) => !e.disconnected));
    if (on) {
      WakelockManager.enable(_wakelockKey, isServer: true);
    } else {
      WakelockManager.disable(_wakelockKey);
    }
  }
}

// Only replace the visible tabs after the entire response has been decoded.
// A partial or duplicate set could otherwise bind a button to a different tab.
List<Client> decodeClientSnapshot(String snapshot) {
  final entries = jsonDecode(snapshot) as List<dynamic>;
  final ids = <int>{};
  return entries.map((entry) {
    final client = Client.fromJson(entry as Map<String, dynamic>);
    if (!ids.add(client.id)) {
      throw const FormatException('Duplicate connection ID');
    }
    return client;
  }).toList(growable: false);
}

enum ClientType {
  remote,
  file,
  camera,
  portForward,
  terminal,
}

class Client {
  int id = 0; // client connections inner count id
  bool _declined = false;
  bool get declined => _declined;
  bool _authorized = false;
  bool get authorized => _authorized;
  set authorized(bool value) {
    _authorized = value;
    _syncClock();
  }

  bool isFileTransfer = false;
  bool isViewCamera = false;
  bool isTerminal = false;
  String portForward = "";
  String name = "";
  String avatar = "";
  String peerId = ""; // peer user's id,show at app
  bool keyboard = false;
  bool clipboard = false;
  bool audio = false;
  bool file = false;
  bool restart = false;
  bool recording = false;
  bool blockInput = false;
  bool privacyMode = false;
  bool _disconnected = false;
  bool get disconnected => _disconnected;
  set disconnected(bool value) {
    _disconnected = value;
    _syncClock();
  }

  bool fromSwitch = false;
  bool inVoiceCall = false;
  String? voiceRequestId;
  bool get incomingVoiceCall => voiceRequestId != null;

  RxInt unreadChatMessageCount = 0.obs;
  // Ephemeral only, never persisted or included in toJson.
  TextEditingValue? chatDraft;
  RxList<CmFileLog> fileTransfers = <CmFileLog>[].obs;

  // Elapsed time belongs to the connection, not the lifetime of its tab.
  Stopwatch _clock = Stopwatch();
  Duration get connectedFor => _clock.elapsed;

  void _syncClock() {
    if (_authorized && !_disconnected) {
      _clock.start();
    } else {
      _clock.stop();
    }
  }

  bool _continues(Client previous) =>
      previous.id == id &&
      previous.peerId == peerId &&
      previous.type_() == type_() &&
      previous.portForward == portForward &&
      !(previous.disconnected && !disconnected) &&
      !(previous.authorized && !authorized);

  void _resumeSession(Client previous) {
    _declined = previous.declined && !authorized;
    _clock = previous._clock;
    unreadChatMessageCount = previous.unreadChatMessageCount;
    fileTransfers = previous.fileTransfers;
    if (!disconnected) chatDraft = previous.chatDraft;
    _syncClock();
  }

  Client(this.id, bool authorized, this.isFileTransfer, this.isViewCamera,
      this.name, this.peerId, this.keyboard, this.clipboard, this.audio) {
    this.authorized = authorized;
  }

  Client.fromJson(Map<String, dynamic> json) {
    id = json['id'];
    authorized = json['authorized'];
    isFileTransfer = json['is_file_transfer'];
    // TODO: no entry then default.
    isViewCamera = json['is_view_camera'];
    isTerminal = json['is_terminal'] ?? false;
    portForward = json['port_forward'];
    name = json['name'];
    avatar = json['avatar'] ?? '';
    peerId = json['peer_id'];
    keyboard = json['keyboard'];
    clipboard = json['clipboard'];
    audio = json['audio'];
    file = json['file'];
    restart = json['restart'];
    recording = json['recording'];
    blockInput = json['block_input'];
    privacyMode = json['privacy_mode'] ?? privacyMode;
    disconnected = json['disconnected'];
    fromSwitch = json['from_switch'];
    inVoiceCall = json['in_voice_call'];
    final requestId = json['voice_request_id'];
    if (json['incoming_voice_call'] == true &&
        !inVoiceCall &&
        requestId is String &&
        requestId.trim().isNotEmpty) {
      voiceRequestId = requestId;
    }
  }

  Map<String, dynamic> toJson() {
    final Map<String, dynamic> data = <String, dynamic>{};
    data['id'] = id;
    data['authorized'] = authorized;
    data['is_file_transfer'] = isFileTransfer;
    data['is_view_camera'] = isViewCamera;
    data['is_terminal'] = isTerminal;
    data['port_forward'] = portForward;
    data['name'] = name;
    data['avatar'] = avatar;
    data['peer_id'] = peerId;
    data['keyboard'] = keyboard;
    data['clipboard'] = clipboard;
    data['audio'] = audio;
    data['file'] = file;
    data['restart'] = restart;
    data['recording'] = recording;
    data['block_input'] = blockInput;
    data['privacy_mode'] = privacyMode;
    data['disconnected'] = disconnected;
    data['from_switch'] = fromSwitch;
    data['in_voice_call'] = inVoiceCall;
    data['incoming_voice_call'] = incomingVoiceCall;
    if (voiceRequestId != null) data['voice_request_id'] = voiceRequestId;
    return data;
  }

  String get connectionLabel => switch (type_()) {
        ClientType.file => 'Transfer file',
        ClientType.camera => 'View camera',
        ClientType.terminal => 'Terminal',
        ClientType.portForward => 'TCP tunneling',
        ClientType.remote => 'Share screen',
      };

  ClientType type_() {
    if (isFileTransfer) {
      return ClientType.file;
    } else if (isViewCamera) {
      return ClientType.camera;
    } else if (isTerminal) {
      return ClientType.terminal;
    } else if (portForward.isNotEmpty) {
      return ClientType.portForward;
    } else {
      return ClientType.remote;
    }
  }
}

String getLoginDialogTag(int id) {
  return kLoginDialogTag + id.toString();
}

showInputWarnAlert(FFI ffi) {
  ffi.dialogManager.show((setState, close, context) {
    submit() {
      AndroidPermissionManager.startAction(kActionAccessibilitySettings);
      close();
    }

    return CustomAlertDialog(
      title: Text(translate("How to get Android input permission?")),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(translate("android_input_permission_tip1")),
          const SizedBox(height: 10),
          Text(translate("android_input_permission_tip2")),
        ],
      ),
      actions: [
        dialogButton("Cancel", onPressed: close, isOutline: true),
        dialogButton("Open System Setting", onPressed: submit),
      ],
      onSubmit: submit,
      onCancel: close,
    );
  });
}

Future<void> showClientsMayNotBeChangedAlert(FFI? ffi) async {
  await ffi?.dialogManager.show((setState, close, context) {
    return CustomAlertDialog(
      title: Text(translate("Permissions")),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(translate("android_permission_may_not_change_tip")),
        ],
      ),
      actions: [
        dialogButton("OK", onPressed: close),
      ],
      onSubmit: close,
      onCancel: close,
    );
  });
}
