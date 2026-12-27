import 'dart:async';
import 'dart:io' show Platform;
import 'dart:ui' show AppExitResponse;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'engine.dart';
import 'theme.dart';

part 'workspace.dart';
part 'devices.dart';
part 'dialogs.dart';

// The Windows runner sends a UTF-8 message for its single workspace. Use
// exactly the same observers, cancellation and cleanup as a system exit.
Future<String> handleWindowRequest(String? request) async {
  if (request != 'close') return 'cancel';
  return (await WidgetsBinding.instance.handleRequestAppExit()).name;
}

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  if (Platform.isWindows) {
    const BasicMessageChannel<String>('geodomlink/window', StringCodec())
        .setMessageHandler(handleWindowRequest);
  }
  final engine = Engine();
  runApp(GeodomLink(dispatch: engine.send, stop: engine.stop));
}

class GeodomLink extends StatelessWidget {
  const GeodomLink({super.key, required this.dispatch, this.stop});
  final Dispatch dispatch;
  final Future<void> Function()? stop;
  @override
  Widget build(BuildContext context) => MaterialApp(
        title: 'GeodomLink',
        debugShowCheckedModeBanner: false,
        theme: linkTheme(),
        darkTheme: linkTheme(brightness: Brightness.dark),
        locale: const Locale('zh', 'CN'),
        supportedLocales: const [Locale('zh', 'CN')],
        localizationsDelegates: GlobalMaterialLocalizations.delegates,
        home: Workspace(dispatch: dispatch, stop: stop),
      );
}

class Workspace extends StatefulWidget {
  const Workspace({super.key, required this.dispatch, this.stop});
  final Dispatch dispatch;
  final Future<void> Function()? stop;
  @override
  State<Workspace> createState() => _WorkspaceState();
}

class _WorkspaceState extends State<Workspace> {
  ColorScheme get colors => Theme.of(context).colorScheme;
  Color get good => colors.brightness == Brightness.dark
      ? const Color(0xff79e2c1)
      : const Color(0xff007b61);
  Color get warn => colors.brightness == Brightness.dark
      ? const Color(0xffffcc86)
      : const Color(0xff9e5700);
  TextStyle get small =>
      TextStyle(fontSize: 14, height: 1.5, color: colors.onSurfaceVariant);
  TextStyle get tiny => small.copyWith(fontSize: 12.5);

  static const titles = ['协作', '互信设备', '端口映射'];
  static const symbols = [
    Icons.space_dashboard_outlined,
    Icons.verified_user_outlined,
    Icons.lan_outlined
  ];
  final invite = TextEditingController();
  final filter = TextEditingController();
  final scroll = ScrollController();
  final searchFocus = FocusNode();
  final _workspaceFocus = FocusNode();
  final _selected = GlobalKey();
  String? _selectedDevice;
  final Set<String> _hidden = {};
  bool _expandHistory = false;
  String _recordKey(Data item) => "${item['id']}:${item['session']}";
  int _retryTicks = 0, _failures = 0;
  late final AppLifecycleListener _lifecycle;
  Future<AppExitResponse>? _exitRequest;
  Completer<void>? _revoking;
  bool _unsavedRevocation = false;
  Timer? _pulse;
  int _intervalMs = 0;
  Timer? _presence;
  Future<void>? _polling;
  int? _revision;
  int _epoch = 0;
  final _clock = Stopwatch()..start();
  Duration? _lastLookup, _lastExternal;
  bool _lookingUp = false;
  bool _busy = false,
      _loadingExternal = false,
      _offering = false,
      _refreshing = false;
  bool _closingExternal = false;
  String? inviteError;
  bool remember = true;
  int tab = 0;
  Data? summary, external;
  String? error;
  List<Data> get links => (summary?['links'] as List? ?? const []).cast<Data>();
  List<Data> get peers => (summary?['peers'] as List? ?? const []).cast<Data>();
  List<Data>? _orderedPeers;
  Data? get host => summary?['host'] as Data?;
  bool get online => summary != null && error == null;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
        onExitRequested: () => _exitRequest ??=
            _requestExit().whenComplete(() => _exitRequest = null));
    _poll();
    _paceReads();
    _presence = Timer.periodic(const Duration(seconds: 65), (_) => _lookup());
  }

  // The native cursor keeps unchanged reads small. React quickly only when
  // a real session, an incoming request or an active refresh needs feedback.
  void _paceReads() {
    if (_exitRequest != null || !mounted) return;
    final ms = links.any(_active)
        ? 250
        : host != null || summary?['refreshing'] == true
            ? 500
            : 900;
    if (_intervalMs == ms) return;
    _intervalMs = ms;
    _pulse?.cancel();
    _pulse = Timer.periodic(Duration(milliseconds: ms), (_) {
      if (_polling != null) return;
      if (_retryTicks > 0) {
        _retryTicks--;
        return;
      }
      unawaited(_poll());
    });
  }

  Future<AppExitResponse> _requestExit() async {
    final saving = _revoking;
    if (saving != null) {
      try {
        await saving.future.timeout(const Duration(seconds: 3));
      } on TimeoutException {
        note('正在保存撤销，请稍后再关闭');
        return AppExitResponse.cancel;
      }
    }
    if (!mounted) return AppExitResponse.exit;
    if (_unsavedRevocation) {
      final exit = await _confirm(
          '撤销尚未保存', '相关设备在本次运行中已被阻止。现在退出，下次打开时原互信可能再次生效。请先在互信设备中重试撤销。', '仍然退出',
          critical: true);
      if (!exit) return AppExitResponse.cancel;
    }
    _pulse?.cancel();
    _presence?.cancel();
    await widget.stop?.call();
    return AppExitResponse.exit;
  }

  @override
  void dispose() {
    _pulse?.cancel();
    _presence?.cancel();
    _lifecycle.dispose();
    invite.dispose();
    filter.dispose();
    searchFocus.dispose();
    _workspaceFocus.dispose();
    scroll.dispose();
    super.dispose();
  }

  void change(VoidCallback fn) {
    if (mounted) setState(fn);
  }

  void note(String text) {
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..clearSnackBars()
      ..showSnackBar(SnackBar(
          content: Text(text),
          behavior: SnackBarBehavior.floating,
          duration: const Duration(seconds: 3)));
  }

  Future<void> copy(String text, {String result = '已复制'}) async {
    try {
      await Clipboard.setData(ClipboardData(text: text));
      note(result);
    } catch (_) {
      note('未能写入剪贴板，请检查系统权限');
    }
  }

  // An explicit action must see its own result even if a timer read was in flight.
  Future<void> _poll() async {
    final prior = _polling;
    if (prior != null) await prior;
    if (!mounted) return;
    await (_polling ??= _readSnapshot().whenComplete(() => _polling = null));
  }

  Future<void> _readSnapshot() async {
    try {
      final cursor = _revision;
      final value = await widget.dispatch(cursor == null
          ? {'op': 'snapshot'}
          : {'op': 'poll', 'revision': cursor});
      if (!mounted) return;
      final first = summary == null;
      if (value['ok'] == true) {
        if (value['unchanged'] == true) {
          if (first || cursor == null || cursor != value['revision']) {
            _readFailed('状态已变化，请重新获取');
          }
          return;
        }
        // A failed snapshot may hide the directory, but cannot clear an
        // outstanding revocation warning. Only a good snapshot can do that.
        _unsavedRevocation = (value['peers'] as List)
            .any((entry) => entry['revocation_pending'] == true);
        _retryTicks = 0;
        _failures = 0;
        final currentIds =
            (value['links'] as List).cast<Data>().map(_recordKey).toSet();
        _revision = value['revision'] as int?;
        change(() {
          _hidden.removeWhere((id) => !currentIds.contains(id));
          _orderedPeers = null;
          summary = value;
          error = null;
        });
        _paceReads();
        if (first) {
          unawaited(_lookup());
          if (tab == 2) unawaited(loadExternal());
        }
      } else {
        _readFailed(value['error'] ?? '连接核心不可用');
      }
    } catch (_) {
      _readFailed('连接核心暂时不可用');
    }
  }

  void _readFailed(String message) {
    // Failed startup (e.g. a second window owns this profile) should not
    // continuously read the same files. Manual refresh always bypasses backoff.
    _revision = null;
    _epoch++;
    _lastExternal = _lastLookup = null;
    if (_failures < 4) _failures++;
    _retryTicks = (1 << _failures) - 1;
    if (summary == null && error == message) return;
    change(() {
      error = message;
      _orderedPeers = null;
      summary = null;
      external = null;
    });
    _paceReads();
  }

  // Opening the same tab or focusing search should not start a new sweep.
  bool _fresh(Duration? at, int seconds) =>
      at != null && _clock.elapsed - at < Duration(seconds: seconds);

  Future<void> _lookup({bool force = false}) async {
    if (_lookingUp ||
        !online ||
        summary?['refreshing'] == true ||
        !force && _fresh(_lastLookup, 30)) return;
    final activeIds = links.where(_active).map((l) => l['id']).toSet();
    if (!peers.any((p) =>
        p['addr'] != null &&
        p['revocation_pending'] != true &&
        !activeIds.contains(p['id']))) return;
    _lookingUp = true;
    final epoch = _epoch;
    try {
      final v = await widget.dispatch({'op': 'refresh'});
      if (!mounted || epoch != _epoch) return;
      if (v['ok'] == true) {
        _lastLookup = _clock.elapsed;
      } else if (force) {
        note(v['error'] ?? '无法刷新设备状态');
      }
    } catch (_) {
      if (mounted && epoch == _epoch && force) note('暂时无法更新设备状态');
    } finally {
      _lookingUp = false;
      if (mounted && epoch == _epoch) await _poll();
    }
  }

  Future<bool> act(Data action,
      {String? done,
      void Function(Data)? onFailure,
      void Function(Data)? onSuccess}) async {
    if (_exitRequest != null) return false;
    if (_busy || !online) {
      note(_busy ? '正在处理上一次操作，请稍候' : '本机连接暂时不可用');
      return false;
    }
    final revoking = action['op'] == 'revoke';
    if (revoking) _revoking = Completer<void>();
    change(() => _busy = true);
    try {
      final response = await widget.dispatch(action);
      if (revoking && response['ok'] != true) _unsavedRevocation = true;
      if (!mounted) return false;
      await _poll();
      if (!mounted) return false;
      if (response['ok'] != true) {
        if (onFailure == null) {
          note(response['error'] ?? '操作未完成，请刷新状态');
        } else {
          onFailure(response);
        }
        return false;
      }
      onSuccess?.call(response);
      if (response['reused'] == true && action['op'] == 'join') {
        note('已定位到原会话，授权范围保持不变');
      } else if (done != null) {
        note(done);
      }
      return true;
    } catch (_) {
      if (revoking) _unsavedRevocation = true;
      note('操作结果未知，请先刷新状态');
      return false;
    } finally {
      if (revoking) {
        _revoking!.complete();
        _revoking = null;
      }
      change(() => _busy = false);
    }
  }

  Future<void> loadExternal({bool force = false}) async {
    if (!online ||
        _loadingExternal ||
        _closingExternal ||
        !force && _fresh(_lastExternal, 5)) return;
    final epoch = _epoch;
    change(() => _loadingExternal = true);
    try {
      final data = await widget.dispatch({'op': 'native_list'});
      if (!mounted || epoch != _epoch) return;
      _lastExternal = data['ok'] == true ? _clock.elapsed : null;
      change(() => external = data);
    } catch (_) {
      if (!mounted || epoch != _epoch) return;
      _lastExternal = null;
      change(() => external = {'ok': false, 'error': '读取已有映射失败，请刷新重试'});
    } finally {
      change(() => _loadingExternal = false);
      if (mounted && epoch != _epoch && online && tab == 2) {
        unawaited(loadExternal());
      }
    }
  }

  void selectTab(int next, {String? device, bool search = false}) {
    if (!mounted) return;
    _workspaceFocus.requestFocus();
    change(() {
      tab = next;
      _selectedDevice = device;
    });
    if (scroll.hasClients) scroll.jumpTo(0);
    if (next == 2) unawaited(loadExternal());
    if (next == 1) unawaited(_lookup());
    if (device != null || search) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || tab != next || _selectedDevice != device) return;
        if (search) {
          searchFocus.requestFocus();
          filter.selection =
              TextSelection(baseOffset: 0, extentOffset: filter.text.length);
          return;
        }
        final ctx = _selected.currentContext;
        if (ctx != null) {
          Scrollable.ensureVisible(ctx,
              duration: const Duration(milliseconds: 190), alignment: .12);
        } else if (scroll.hasClients) {
          scroll.jumpTo(0);
        }
      });
    }
  }

  Key rowKey(Data item) => _selectedDevice == item['id']
      ? _selected
      : ValueKey('session-${_recordKey(item)}');

  Widget _destinationIcon(int index, {Color? color, double? size}) {
    final icon = Icon(symbols[index], size: size, color: color);
    if (index != 0) return icon;
    final count = links
        .where((l) => l['direction'] == 'in' && l['phase'] == 'pending')
        .length;
    if (count == 0) return icon;
    return Tooltip(
        message: '$count 条待确认申请，点击查看',
        child: Badge.count(
            key: const ValueKey('pending_badge'), count: count, child: icon));
  }

  Data command(String op, Data l) =>
      {'op': op, 'id': l['id'], 'session': l['session']};
  Future<void> refresh() async {
    if (_refreshing) return;
    change(() => _refreshing = true);
    try {
      await _poll();
      if (!mounted || !online) return;
      if (tab == 2) {
        await loadExternal(force: true);
      } else {
        await _lookup(force: true);
      }
    } finally {
      change(() => _refreshing = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final width = MediaQuery.sizeOf(context).width;
    final large = width >= 800;
    final compact = width < 600;
    final readyCount = links.where((l) => l['phase'] == 'ready').length;
    final approvals =
        links.where((l) => l['phase'] == 'pending' && l['direction'] == 'in');
    final insets = compact ? 16.0 : 28.0;
    final directory = online && tab == 1 ? devices() : null;
    Widget content(Widget child) => Align(
        alignment: Alignment.topCenter,
        child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 1072),
            child: SizedBox(width: double.infinity, child: child)));
    return CallbackShortcuts(
        bindings: {
          const SingleActivator(LogicalKeyboardKey.f5): refresh,
          const SingleActivator(LogicalKeyboardKey.digit1, control: true): () =>
              selectTab(0),
          const SingleActivator(LogicalKeyboardKey.digit2, control: true): () =>
              selectTab(1, search: true),
          const SingleActivator(LogicalKeyboardKey.digit3, control: true): () =>
              selectTab(2),
          const SingleActivator(LogicalKeyboardKey.keyF, control: true): () =>
              selectTab(1, search: true),
          const SingleActivator(LogicalKeyboardKey.escape): () {
            if (tab == 1 && filter.text.isNotEmpty) clearSearch();
            _workspaceFocus.requestFocus();
          }
        },
        child: Focus(
            focusNode: _workspaceFocus,
            autofocus: true,
            child: Scaffold(
              body: SafeArea(
                  child: Row(children: [
                if (large) ...[_rail(), const VerticalDivider(width: 1)],
                Expanded(
                    child: Column(children: [
                  if (!large)
                    ColoredBox(
                        color: colors.surface,
                        child: Padding(
                            padding: const EdgeInsets.fromLTRB(16, 11, 12, 11),
                            child: Row(children: [
                              const Expanded(
                                  child: FittedBox(
                                      alignment: Alignment.centerLeft,
                                      fit: BoxFit.scaleDown,
                                      child: Wordmark())),
                              IconButton(
                                  onPressed: online ? editName : null,
                                  tooltip: '本机身份',
                                  icon: const Icon(Icons.computer_outlined)),
                              IconButton(
                                  onPressed: help,
                                  tooltip: '关于',
                                  icon: const Icon(Icons.help_outline))
                            ]))),
                  Expanded(
                      child: SelectionArea(
                          child: ListView.builder(
                              controller: scroll,
                              padding: EdgeInsets.all(insets),
                              itemCount: 1 + (directory?.count ?? 0),
                              itemBuilder: (_, index) {
                                if (index > 0)
                                  return content(directory!.row(index - 1));
                                return content(Column(
                                    crossAxisAlignment:
                                        CrossAxisAlignment.stretch,
                                    children: [
                                      Row(children: [
                                        Expanded(
                                            child: Text(titles[tab],
                                                style: titleLarge)),
                                        if (online &&
                                            readyCount > 0 &&
                                            width > 410)
                                          BadgeText('$readyCount 个连接',
                                              color: good),
                                        if (_busy || _refreshing)
                                          const Padding(
                                              padding:
                                                  EdgeInsets.only(left: 12),
                                              child: SizedBox.square(
                                                  dimension: 16,
                                                  child:
                                                      CircularProgressIndicator(
                                                          strokeWidth: 2))),
                                        IconButton(
                                            tooltip: '刷新 (F5)',
                                            onPressed:
                                                _refreshing ? null : refresh,
                                            icon: Icon(Icons.refresh_rounded,
                                                color: colors.onSurfaceVariant,
                                                size: 22)),
                                      ]),
                                      const SizedBox(height: 16),
                                      if (!online)
                                        _offline()
                                      else ...[
                                        if ((summary?['notice'] ?? '') != '')
                                          Panel(Text(summary!['notice'],
                                              style: TextStyle(
                                                  color: colors.error))),
                                        for (final l in approvals)
                                          Padding(
                                              key: rowKey(l),
                                              padding: const EdgeInsets.only(
                                                  bottom: 16),
                                              child: approval(l)),
                                        if (tab == 0)
                                          ...overview(compact)
                                        else if (directory != null)
                                          ...directory.header
                                        else
                                          ...mappings(),
                                      ],
                                    ]));
                              }))),
                ])),
              ])),
              bottomNavigationBar: large
                  ? null
                  : NavigationBar(
                      backgroundColor: colors.surface,
                      indicatorColor: colors.primaryContainer,
                      selectedIndex: tab,
                      onDestinationSelected: selectTab,
                      height: 69,
                      destinations: [
                          for (var n = 0; n < titles.length; n++)
                            NavigationDestination(
                                icon: _destinationIcon(n, size: 22),
                                label: titles[n])
                        ]),
            )));
  }

  Widget _offline() => error == null
      ? const Center(child: CircularProgressIndicator())
      : Panel(Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          const Text('无法打开本机工作区', style: heading),
          gap,
          Text(error!, style: small),
          gap,
          OutlinedButton(onPressed: _poll, child: const Text('重试'))
        ]));
  Widget _rail() => Container(
      color: colors.surface,
      width: 211,
      padding: const EdgeInsets.fromLTRB(14, 26, 14, 16),
      child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        const Padding(
            padding: EdgeInsets.symmetric(horizontal: 8),
            child: FittedBox(
                alignment: Alignment.centerLeft,
                fit: BoxFit.scaleDown,
                child: Wordmark())),
        const SizedBox(height: 26),
        Expanded(
            child: ListView(children: [
          for (var n = 0; n < titles.length; n++)
            Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: Material(
                    color:
                        tab == n ? colors.primaryContainer : Colors.transparent,
                    borderRadius: BorderRadius.circular(10),
                    child: InkWell(
                        borderRadius: BorderRadius.circular(10),
                        onTap: () => selectTab(n),
                        child: Padding(
                            padding: const EdgeInsets.symmetric(
                                horizontal: 14, vertical: 13),
                            child: Row(children: [
                              _destinationIcon(n,
                                  color: tab == n
                                      ? colors.primary
                                      : colors.onSurfaceVariant,
                                  size: 20),
                              const SizedBox(width: 13),
                              Expanded(
                                  child: Text(titles[n],
                                      style: TextStyle(
                                          color: tab == n
                                              ? colors.primary
                                              : colors.onSurface,
                                          fontSize: 14.5,
                                          fontWeight: tab == n
                                              ? FontWeight.w700
                                              : FontWeight.w500))),
                            ]))))),
        ])),
        TextButton.icon(
            onPressed: help,
            icon: Icon(Icons.help_outline_rounded,
                size: 18, color: colors.onSurfaceVariant),
            label: Text('使用帮助', style: small),
            style: TextButton.styleFrom(alignment: Alignment.centerLeft)),
        const Divider(),
        gap,
        if (online)
          Material(
              color: Colors.transparent,
              child: InkWell(
                  onTap: editName,
                  borderRadius: BorderRadius.circular(10),
                  child: Padding(
                      padding: const EdgeInsets.all(8),
                      child: Row(children: [
                        const Glyph(Icons.computer_rounded, size: 34),
                        gap,
                        Expanded(
                            child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                              Text(summary!['name'],
                                  style: TextStyle(
                                      fontWeight: FontWeight.w600,
                                      color: colors.onSurface),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis),
                              Text(
                                  host != null
                                      ? '允许接入'
                                      : '本机 · ${platformFor(summary!['os'])}',
                                  style: tiny),
                            ])),
                        Icon(Icons.more_horiz,
                            size: 17, color: colors.onSurfaceVariant)
                      ])))),
      ]));
}
