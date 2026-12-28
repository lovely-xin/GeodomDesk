import 'dart:convert';
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/desktop/widgets/tabbar_widget.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';

const double _kColumn1Width = 30;
const double _kColumn4Width = 100;
const double _kRowHeight = 60;
const double _kTextLeftMargin = 20;

class _PortForward {
  int localPort;
  String remoteHost;
  int remotePort;

  _PortForward.fromJson(List<dynamic> json)
      : localPort = json[0] as int,
        remoteHost = json[1] as String,
        remotePort = json[2] as int;
}

class PortForwardPage extends StatefulWidget {
  PortForwardPage({
    Key? key,
    required this.id,
    required this.password,
    this.loginMethod = '',
    required this.tabController,
    required this.isRDP,
    required this.isSharedPassword,
    this.forceRelay,
    this.connToken,
  }) : super(key: key);
  final String id;
  final String? password;
  final String loginMethod;
  final DesktopTabController tabController;
  final bool isRDP;
  final bool? forceRelay;
  final bool? isSharedPassword;
  final String? connToken;
  final _lastState = SimpleWrapper<_PortForwardPageState?>(null);

  FFI get ffi => _lastState.value!._ffi;

  ({SessionID id, Future<bool> result})? closeSession() {
    final state = _lastState.value;
    if (state == null) return null;
    return (id: state._ffi.sessionId, result: state.closeSession());
  }

  @override
  State<PortForwardPage> createState() {
    final state = _PortForwardPageState();
    _lastState.value = state;
    return state;
  }
}

class _PortForwardPageState extends State<PortForwardPage>
    with AutomaticKeepAliveClientMixin {
  final TextEditingController localPortController = TextEditingController();
  final TextEditingController remoteHostController = TextEditingController();
  final TextEditingController remotePortController = TextEditingController();
  RxList<_PortForward> pfs = RxList.empty(growable: true);
  late final FFI _ffi;
  Future<bool>? _closing;
  bool get _active => mounted && _closing == null;
  final ScrollController _scrollController = ScrollController();
  final RxList<Map<String, dynamic>> cliTunnels = <Map<String, dynamic>>[].obs;
  Timer? _cliTimer;
  bool _refreshingCli = false;
  bool _adding = false;
  final _configError = false.obs;
  final _accountChanged = false.obs;
  bool _refreshPending = false;
  String _lastCliJson = '[]';
  final RxnString _cliError = RxnString();
  final RxSet<String> _closingIds = <String>{}.obs;

  bool get _hasLiveCliTunnels =>
      cliTunnels.any((t) => t['state'] == 'listening' || t['state'] == 'active');

  void _scheduleCliRefresh() {
    _cliTimer?.cancel();
    if (!_active || widget.isRDP) return;
    _cliTimer = Timer(
      Duration(seconds: _hasLiveCliTunnels ? 2 : 5),
      refreshCliTunnels,
    );
  }


  @override
  void initState() {
    super.initState();
    _ffi = FFI(null);
    _ffi.start(widget.id,
        isPortForward: true,
        password: widget.password,
        loginMethod: widget.loginMethod,
        isSharedPassword: widget.isSharedPassword,
        forceRelay: widget.forceRelay,
        connToken: widget.connToken,
        isRdp: widget.isRDP);
    if (!widget.isRDP) {
      refreshTunnelConfig();
      refreshCliTunnels();
    }
    Get.put<FFI>(_ffi, tag: 'pf_${widget.id}');
    debugPrint("Port forward page init success with id ${widget.id}");
    // Call onSelected in post frame callback, since we cannot guarantee that the callback will not call setState.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!_active) return;
      final tabs = widget.tabController;
      if (tabs.length > 0 && tabs.state.value.selectedTabInfo.key == widget.id) {
        tabs.onSelected?.call(widget.id);
      }
    });
  }

  Future<bool> closeSession() => _closing ??= _closeSession();

  Future<bool> _closeSession() async {
    _cliTimer?.cancel();
    final tag = 'pf_${widget.id}';
    if (Get.isRegistered<FFI>(tag: tag) &&
        identical(Get.find<FFI>(tag: tag), _ffi)) {
      Get.delete<FFI>(tag: tag);
    }
    _ffi.dialogManager.dismissAll();
    try {
      await _ffi.close(requireNativeClose: true);
      return true;
    } catch (_) {
      debugPrint('Could not close the port forwarding session.');
      return false;
    }
  }

  @override
  void dispose() {
    unawaited(closeSession());
    widget._lastState.value = null;
    localPortController.dispose();
    remoteHostController.dispose();
    remotePortController.dispose();
    _scrollController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    super.build(context);
    return Scaffold(
      backgroundColor: Theme.of(context).scaffoldBackgroundColor,
      body: Container(
        decoration: BoxDecoration(
            border: Border.all(
                width: 20,
                color: Theme.of(context).scaffoldBackgroundColor)),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            buildPrompt(context),
            Flexible(
              child: Container(
                decoration: BoxDecoration(
                    color: Theme.of(context).colorScheme.background,
                    border: Border.all(width: 1, color: MyTheme.border)),
                child: widget.isRDP ? buildRdp(context) : buildTunnel(context),
              ),
            ),
          ],
        ),
      ),
    );
  }

  buildPrompt(BuildContext context) {
    return Obx(() {
      final stale =
          _accountChanged.value || _cliError.value != null || _configError.value;
      final listening = !stale && pfs.isEmpty && _hasLiveCliTunnels;
      var title = listening ? 'Listening ...' : 'TCP tunneling';
      if (_accountChanged.value) {
        title = 'Account changed. Close this tab and reconnect.';
      } else if (_cliError.value != null) {
        title = 'CLI tunnel status unavailable';
      } else if (_configError.value) {
        title = 'Not available';
      }
      return Offstage(
          offstage: !stale && pfs.isEmpty && !_hasLiveCliTunnels && !widget.isRDP,
          child: Container(
              width: double.infinity,
              constraints: const BoxConstraints(minHeight: 48),
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              color: stale ? const Color(0xff8a5200)
                  : listening ? const Color(0xFF1B7F4B) : const Color(0xff39556c),
              child: Column(
                  mainAxisSize: MainAxisSize.min,
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    Text(
                      translate(title),
                      style: const TextStyle(
                        fontSize: 14.5,
                        fontWeight: FontWeight.w600,
                        color: Colors.white,
                      ),
                    ),
                    if (!_accountChanged.value) ...[
                      const SizedBox(height: 2),
                      Text(
                        translate(!widget.isRDP &&
                                pfs.isEmpty &&
                                (_hasLiveCliTunnels || _cliError.value != null)
                            ? 'CLI tunnel lifetime'
                            : 'not_close_tcp_tip'),
                        textAlign: TextAlign.center,
                        style: const TextStyle(
                            fontSize: 12, color: Color(0xFFE2F5EA), height: 1.3),
                      ),
                    ],
                  ])).marginOnly(bottom: 8),
        );
    });
  }

  buildTunnel(BuildContext context) {
    text(String label) => Expanded(
        child: Text(translate(label)).marginOnly(left: _kTextLeftMargin));

    return Theme(
      data: Theme.of(context).copyWith(
        colorScheme: Theme.of(context).colorScheme,
      ),
      child: Obx(() => ListView.builder(
          controller: _scrollController,
          itemCount: pfs.length + cliTunnels.length + 2 + (_cliError.value == null ? 0 : 1),
          itemBuilder: ((context, index) {
            if (_cliError.value != null && index == pfs.length + cliTunnels.length + 2) {
              final theme = Theme.of(context);
              final isDark = theme.brightness == Brightness.dark;
              final errorColor = theme.colorScheme.error;
              return Container(
                margin: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
                padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
                decoration: BoxDecoration(
                  color: errorColor.withOpacity(isDark ? 0.14 : 0.08),
                  borderRadius: BorderRadius.circular(6),
                  border: Border.all(
                      color: errorColor.withOpacity(isDark ? 0.30 : 0.22)),
                ),
                child: Row(
                  children: [
                    Icon(Icons.error_outline_rounded,
                            size: 18, color: errorColor)
                        .marginOnly(right: 10),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Text(
                            translate('CLI tunnel status unavailable'),
                            style: theme.textTheme.bodyMedium?.copyWith(
                              fontWeight: FontWeight.w500,
                              color: errorColor,
                            ),
                          ),
                          const SizedBox(height: 2),
                          Text(
                            _cliError.value!,
                            maxLines: 2,
                            overflow: TextOverflow.ellipsis,
                            style: theme.textTheme.bodySmall,
                          ),
                        ],
                      ),
                    ),
                    IconButton(
                      tooltip: translate('Refresh tunnel status'),
                      icon: const Icon(Icons.refresh_rounded, size: 18),
                      onPressed: () => refreshCliTunnels(force: true),
                    ),
                  ],
                ),
              );
            }
            if (index == 0) {
              return Container(
                constraints: const BoxConstraints(minHeight: 25),
                color: Theme.of(context).scaffoldBackgroundColor,
                child: Row(children: [
                  text('Local Port'),
                  const SizedBox(width: _kColumn1Width),
                  text('Remote Host'),
                  text('Remote Port'),
                  SizedBox(
                      width: _kColumn4Width, child: Text(translate('Action')))
                ]),
              );
            } else if (index == 1) {
              return buildTunnelAddRow(context);
            } else {
              if (index - 2 < pfs.length) {
                return buildTunnelDataRow(context, pfs[index - 2], index - 2);
              }
              return buildCliTunnelRow(
                  context, cliTunnels[index - 2 - pfs.length], index - 2);
            }
          }))),
    );
  }

  Future<void> _addPortForward() async {
    if (!_active || _adding) return;
    final localPort = int.tryParse(localPortController.text.trim());
    final remotePort = int.tryParse(remotePortController.text.trim());
    final remoteHost = remoteHostController.text.trim();
    if (localPort == null || localPort < 1 || localPort > 65535 ||
        remotePort == null || remotePort < 1 || remotePort > 65535) {
      showToast(translate('Invalid port'));
      return;
    }
    refreshTunnelConfig();
    if (_accountChanged.value) {
      showToast(translate('Account changed. Close this tab and reconnect.'));
      return;
    }
    if (_configError.value) {
      showToast(translate('Not available'));
      return;
    }
    if (pfs.any((rule) => rule.localPort == localPort) ||
        (_cliError.value == null && cliTunnels.any((t) =>
            (t['state'] == 'listening' || t['state'] == 'active') &&
            t['local_port'].toString() == localPort.toString()))) {
      showToast("${translate('Local Port')} $localPort · ${translate('Already exists')}");
      return;
    }
    _adding = true;
    final host = remoteHost.isEmpty ? 'localhost' : remoteHost;
    try {
      await bind.sessionAddPortForward(
          sessionId: _ffi.sessionId,
          localPort: localPort,
          remoteHost: host,
          remotePort: remotePort);
      if (!_active) return;
      refreshTunnelConfig();
      if (_configError.value || !pfs.any((rule) =>
          rule.localPort == localPort && rule.remoteHost == host &&
          rule.remotePort == remotePort)) {
        showToast(translate('Failed'));
        return;
      }
      if (localPortController.text.trim() != localPort.toString() ||
          remotePortController.text.trim() != remotePort.toString() ||
          remoteHostController.text.trim() != remoteHost) return;
      localPortController.clear();
      remoteHostController.clear();
      remotePortController.clear();
    } catch (_) {
      if (!_active) return;
      refreshTunnelConfig();
      showToast(translate(_accountChanged.value
          ? 'Account changed. Close this tab and reconnect.'
          : 'Failed'));
    } finally {
      _adding = false;
    }
  }

  buildTunnelAddRow(BuildContext context) {
    var portInputFormatter = [
      FilteringTextInputFormatter.allow(RegExp(
          r'^([0-9]|[1-9]\d|[1-9]\d{2}|[1-9]\d{3}|[1-5]\d{4}|6[0-4]\d{3}|65[0-4]\d{2}|655[0-2]\d|6553[0-5])$'))
    ];

    return Container(
      height: _kRowHeight,
      decoration:
          BoxDecoration(color: Theme.of(context).colorScheme.background),
      child: Row(children: [
        buildTunnelInputCell(context,
            controller: localPortController,
            inputFormatters: portInputFormatter,
            onSubmitted: (_) => _addPortForward()),
        const SizedBox(
            width: _kColumn1Width, child: Icon(Icons.arrow_forward_sharp)),
        buildTunnelInputCell(context,
            controller: remoteHostController,
            hint: 'localhost',
            onSubmitted: (_) => _addPortForward()),
        buildTunnelInputCell(context,
            controller: remotePortController,
            inputFormatters: portInputFormatter,
            onSubmitted: (_) => _addPortForward()),
        ElevatedButton(
          onPressed: _addPortForward,
          child: Text(
            translate('Add'),
          ),
        ).marginSymmetric(horizontal: 10),
      ]),
    );
  }

  buildTunnelInputCell(BuildContext context,
      {required TextEditingController controller,
      List<TextInputFormatter>? inputFormatters,
      String? hint,
      ValueChanged<String>? onSubmitted}) {
    return Expanded(
      child: Padding(
          padding: const EdgeInsets.all(10.0),
          child: TextField(
              controller: controller,
              inputFormatters: inputFormatters,
              onSubmitted: onSubmitted,
              decoration: InputDecoration(
                hintText: hint,
              )).workaroundFreezeLinuxMint()),
    );
  }

  Widget buildTunnelDataRow(BuildContext context, _PortForward pf, int index) {
    final theme = Theme.of(context);
    text(String label) => Expanded(
        child: Tooltip(
            message: label,
            child: Text(label,
                style: const TextStyle(fontSize: 20),
                maxLines: 1,
                overflow: TextOverflow.ellipsis)).marginOnly(left: _kTextLeftMargin));

    final isDark = theme.brightness == Brightness.dark;
    return Container(
      height: _kRowHeight,
      decoration: BoxDecoration(
          color: index % 2 == 0
              ? (isDark ? const Color(0xFF202020) : const Color(0xFFF4F5F6))
              : theme.colorScheme.background),
      child: Row(children: [
        Expanded(
          child: Row(mainAxisSize: MainAxisSize.min, children: [
            Flexible(
              child: Text(pf.localPort.toString(),
                  style: const TextStyle(fontSize: 20),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis),
            ),
            if (pf.localPort > 0)
              IconButton(
                tooltip: translate('Copy local address'),
                icon: Icon(Icons.content_copy_rounded,
                    size: 14,
                    color: theme.textTheme.bodySmall?.color?.withOpacity(0.75)),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(minWidth: 26, minHeight: 26),
                visualDensity: VisualDensity.compact,
                onPressed: () {
                  Clipboard.setData(
                      ClipboardData(text: '127.0.0.1:${pf.localPort}'));
                  showToast(translate('Copied'));
                },
              ).marginOnly(left: 2),
          ]).marginOnly(left: _kTextLeftMargin),
        ),
        const SizedBox(width: _kColumn1Width),
        text(pf.remoteHost),
        text(pf.remotePort.toString()),
        SizedBox(
          width: _kColumn4Width,
          child: IconButton(
            icon: const Icon(Icons.close),
            onPressed: () async {
              try {
                if (!_active) return;
                await bind.sessionRemovePortForward(
                    sessionId: _ffi.sessionId, localPort: pf.localPort);
              } catch (_) {
                if (_active) {
                  showToast(translate(
                      'Could not save the change. The tunnel rule may return next time.'));
                }
              } finally {
                if (_active) refreshTunnelConfig();
              }
            },
          ),
        ),
      ]),
    );
  }

  Future<void> refreshCliTunnels({bool force = false}) async {
    if (!_active) return;
    if (_refreshingCli) {
      _refreshPending = true;
      return;
    }
    _refreshingCli = true;
    try {
      final raw = await bind.mainListCliTunnels(id: widget.id);
      if (!_active) return;
      if (!force && raw == _lastCliJson && _cliError.value == null && raw.startsWith('[')) {
        return;
      }
      final value = jsonDecode(raw);
      if (value is! List) throw Exception(value['error'] ?? 'Cannot list CLI tunnels');
      _lastCliJson = raw;
      cliTunnels.assignAll(value.cast<Map<String, dynamic>>());
      _cliError.value = null;
    } catch (error) {
      // Keep the last observed rows; a failed refresh does not prove that a mapping closed.
      if (_active && _cliError.value != error.toString()) {
        _cliError.value = error.toString();
        debugPrint('CLI tunnel refresh: $error');
      }
    } finally {
      _refreshingCli = false;
      if (_refreshPending && _active) {
        _refreshPending = false;
        _cliTimer?.cancel();
        _cliTimer = Timer(Duration.zero, refreshCliTunnels);
      } else {
        _scheduleCliRefresh();
      }
    }
  }

  Widget buildCliTunnelRow(
      BuildContext context, Map<String, dynamic> tunnel, int rowIndex) {
    final theme = Theme.of(context);
    final isDark = theme.brightness == Brightness.dark;
    Widget cell(String value) => Expanded(
        child: Tooltip(
            message: value,
            child: Text(value,
                style: const TextStyle(fontSize: 20),
                maxLines: 1,
                overflow: TextOverflow.ellipsis)).marginOnly(left: _kTextLeftMargin));
    final id = tunnel['tunnel_id'] as String;
    final localPort = tunnel['local_port'] is int
        ? tunnel['local_port'] as int
        : int.tryParse('${tunnel['local_port']}') ?? 0;
    final endpointLabel = localPort > 0 ? '$localPort' : 'SSH';
    // The last snapshot stays readable during a transient query failure,
    // but it is no longer evidence of an active listener.
    final rawState = _cliError.value == null ? tunnel['state'] : null;
    final isActive = rawState == 'active';
    final isListening = rawState == 'listening';
    final state = isActive
        ? translate('Active')
        : isListening
            ? translate('Listening ...')
            : translate('Status unavailable');
    final transportRaw = (tunnel['transport'] ?? '').toString();
    final transport = transportRaw.isNotEmpty
        ? transportRaw
        : translate(tunnel['direct'] == true ? 'Direct' : 'Relay');
    final routeTag = tunnel['multiplexed'] == true ? '$transport · mux' : transport;
    final activeCount = _cliError.value == null ? tunnel['active_connections'] : null;
    final connSuffix = activeCount is int && activeCount > 0 ? ' · $activeCount' : '';
    final purpose = (tunnel['purpose'] ?? '').toString().trim();
    final lastError = (tunnel['last_error'] ?? '').toString().trim();
    final tooltipParts = <String>[
      '${translate('CLI tunnel')} · $id · PID ${tunnel['owner_pid']}',
      state,
      routeTag,
      if (purpose.isNotEmpty) purpose,
      if (lastError.isNotEmpty) lastError,
    ];
    final Color badgeColor = lastError.isNotEmpty
        ? theme.colorScheme.error
        : isActive
            ? (isDark ? const Color(0xFF4ADE80) : const Color(0xFF15803D))
            : isListening
                ? (isDark ? const Color(0xFF58A6FF) : MyTheme.accent)
                : (theme.textTheme.bodySmall?.color ?? Colors.grey);
    final metaDetail = lastError.isNotEmpty
        ? '$routeTag$connSuffix · $lastError'
        : purpose.isNotEmpty
            ? '$routeTag$connSuffix · $purpose'
            : '$routeTag$connSuffix';
    final metaStyle = theme.textTheme.bodySmall?.copyWith(
      fontSize: 11.5,
      color: lastError.isNotEmpty
          ? theme.colorScheme.error
          : theme.textTheme.bodySmall?.color?.withOpacity(0.8),
    );
    return Container(
      constraints: const BoxConstraints(minHeight: _kRowHeight),
      padding: const EdgeInsets.symmetric(vertical: 8),
      decoration: BoxDecoration(
        color: rowIndex % 2 == 0
            ? (isDark ? const Color(0xFF202020) : const Color(0xFFF4F5F6))
            : theme.colorScheme.background,
      ),
      child: Row(children: [
        Expanded(child: Tooltip(
          message: tooltipParts.join(' · '),
          child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Row(mainAxisSize: MainAxisSize.min, children: [
                  Flexible(
                      child: Text(endpointLabel,
                          style: const TextStyle(fontSize: 20),
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis)),
                  if (localPort > 0)
                    IconButton(
                      tooltip: translate('Copy local address'),
                      icon: Icon(Icons.content_copy_rounded,
                          size: 14,
                          color: theme.textTheme.bodySmall?.color
                              ?.withOpacity(0.75)),
                      padding: EdgeInsets.zero,
                      constraints:
                          const BoxConstraints(minWidth: 26, minHeight: 26),
                      visualDensity: VisualDensity.compact,
                      onPressed: () {
                        Clipboard.setData(
                            ClipboardData(text: '127.0.0.1:$localPort'));
                        showToast(translate('Copied'));
                      },
                    ).marginOnly(left: 2),
                ]),
                const SizedBox(height: 2),
                Wrap(
                  spacing: 6,
                  runSpacing: 2,
                  crossAxisAlignment: WrapCrossAlignment.center,
                  children: [
                    Container(
                      padding: const EdgeInsets.symmetric(
                          horizontal: 6, vertical: 1.5),
                      decoration: BoxDecoration(
                        color: badgeColor.withOpacity(isDark ? 0.18 : 0.11),
                        borderRadius: BorderRadius.circular(4),
                      ),
                      child: Text(
                        'CLI · $state',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 10.5,
                          fontWeight: FontWeight.w500,
                          color: badgeColor,
                          height: 1.2,
                        ),
                      ),
                    ),
                    Text(metaDetail,
                        style: metaStyle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis),
                  ],
                ),
              ]).marginOnly(left: _kTextLeftMargin),
        )),
        SizedBox(
          width: _kColumn1Width,
          child: Icon(
            Icons.arrow_forward_rounded,
            size: 16,
            color: theme.textTheme.bodySmall?.color?.withOpacity(0.5),
          ),
        ),
        cell('${tunnel['remote_host']}'),
        cell('${tunnel['remote_port']}'),
        SizedBox(width: _kColumn4Width, child: Obx(() {
          final closing = _closingIds.contains(id);
          return IconButton(
            tooltip: translate('Close CLI tunnel'),
            icon: const Icon(Icons.close),
            onPressed: closing ? null : () async {
              if (!_active) return;
              _closingIds.add(id);
              try {
                final value = jsonDecode(await bind.mainCloseCliTunnel(id: widget.id, tunnelId: id));
                if (!_active) return;
                if (value['error'] != null) throw Exception(value['error']);
                cliTunnels.removeWhere((item) => item['tunnel_id'] == id);
                _lastCliJson = '';
                await refreshCliTunnels(force: true);
              } catch (error) {
                if (_active) ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(error.toString())));
              } finally {
                if (_active) _closingIds.remove(id);
              }
            },
          );
        })),
      ]),
    );
  }

  void refreshTunnelConfig() {
    if (!_active) return;
    try {
      // The device ID can be the same in two accounts. Only this session
      // owns the mappings that the close buttons below can stop.
      final value = bind.sessionGetCommonSync(
          sessionId: _ffi.sessionId, key: 'port_forwards', param: '');
      final config = jsonDecode(value ?? '');
      if (config is! Map<String, dynamic> ||
          config['current_profile'] is! bool) {
        throw const FormatException();
      }
      final infos = config['port_forwards'] as List;
      final result = <_PortForward>[];
      for (final e in infos) {
        if (e is! List || e.length < 3) throw const FormatException();
        result.add(_PortForward.fromJson(e));
      }
      pfs.value = result;
      _accountChanged.value = config['current_profile'] == false;
      _configError.value = false;
    } catch (error) {
      _configError.value = true;
      debugPrint('Port forward config refresh failed');
    }
  }

  buildRdp(BuildContext context) {
    text1(String label) => Expanded(
        child: Text(translate(label)).marginOnly(left: _kTextLeftMargin));
    text2(String label) => Expanded(
            child: Text(
          label,
          style: const TextStyle(fontSize: 20),
        ).marginOnly(left: _kTextLeftMargin));
    return Theme(
      data: Theme.of(context)
          .copyWith(colorScheme: Theme.of(context).colorScheme),
      child: ListView.builder(
          controller: _scrollController,
          itemCount: 2,
          itemBuilder: ((context, index) {
            if (index == 0) {
              return Container(
                height: 25,
                color: Theme.of(context).scaffoldBackgroundColor,
                child: Row(children: [
                  text1('Local Port'),
                  const SizedBox(width: _kColumn1Width),
                  text1('Remote Host'),
                  text1('Remote Port'),
                ]),
              );
            } else {
              return Container(
                height: _kRowHeight,
                decoration: BoxDecoration(
                    color: Theme.of(context).colorScheme.background),
                child: Row(children: [
                  Expanded(
                    child: Align(
                      alignment: Alignment.centerLeft,
                      child: SizedBox(
                        width: 120,
                        child: ElevatedButton(
                          onPressed: () async {
                            try {
                              if (!_active) return;
                              await bind.sessionNewRdp(sessionId: _ffi.sessionId);
                            } catch (_) {
                              if (_active) {
                                showToast(translate(
                                    'Could not start this session. Close the previous window and try again.'));
                              }
                            }
                          },
                          child: Text(
                            translate('New RDP'),
                          ),
                        ).marginSymmetric(vertical: 10),
                      ).marginOnly(left: 20),
                    ),
                  ),
                  const SizedBox(
                      width: _kColumn1Width,
                      child: Icon(Icons.arrow_forward_sharp)),
                  text2('localhost'),
                  text2('RDP'),
                ]),
              );
            }
          })),
    );
  }

  @override
  bool get wantKeepAlive => true;
}
