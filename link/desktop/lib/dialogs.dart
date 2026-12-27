part of 'main.dart';

extension Dialogs on _WorkspaceState {
  Future<bool> _confirm(String title, String body, String label,
      {bool critical = false}) async {
    final accepted = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
              scrollable: true,
              title: Text(title, style: heading),
              content: SizedBox(width: 360, child: Text(body, style: small)),
              actions: [
                TextButton(
                    onPressed: () => Navigator.pop(ctx),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => Navigator.pop(ctx, true),
                    style: critical
                        ? FilledButton.styleFrom(
                            backgroundColor: colors.error,
                            foregroundColor: colors.onError)
                        : null,
                    child: Text(label))
              ],
            ));
    return accepted == true && mounted;
  }

  Future<void> help() async {
    await showDialog<void>(
        context: context,
        builder: (ctx) => AlertDialog(
              scrollable: true,
              title: const FittedBox(
                  alignment: Alignment.centerLeft,
                  fit: BoxFit.scaleDown,
                  child: Wordmark()),
              content: SizedBox(
                  width: 400,
                  child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Text(
                            '版本 ${summary?['version'] ?? '—'} · ${platformFor(summary?['os'])}',
                            style: tiny),
                        const SizedBox(height: 20),
                        const Text('首次协作', style: heading),
                        gap,
                        Text('一方创建邀请，另一方粘贴加入。核对设备标识，选择仅本次或长期互信。邀请一次有效，请直接发给对方。',
                            style: small),
                        const SizedBox(height: 18),
                        const Text('下次连接', style: heading),
                        gap,
                        Text(
                            '已有互信时可直接允许接入，不用再发邀请。记住地址后，每次手动打开程序即可接入。暂停接入会取消这项设置。',
                            style: small),
                        const SizedBox(height: 18),
                        const Text('快捷操作', style: heading),
                        gap,
                        Text(
                            'Ctrl + 1、2、3 切换页面。Ctrl + F 查找设备，唯一匹配时按回车连接或查看。Esc 清空筛选，F5 刷新。',
                            style: small),
                        const SizedBox(height: 18),
                        const Text('映射范围', style: heading),
                        gap,
                        Text(
                            '点「创建映射」自动分配端口，或点「指定端口」自行选择。本机链接只读展示协作状态，断开时自动释放。已有 GeodomDesk TCP 映射单独管理。',
                            style: small),
                      ])),
              actions: [
                FilledButton(
                    onPressed: () => Navigator.pop(ctx),
                    child: const Text('知道了'))
              ],
            ));
  }

  Future<void> editName() async {
    final current = summary!;
    String name = current['name'];
    final field = GlobalKey<FormFieldState<String>>();
    void save(BuildContext ctx) {
      if (field.currentState?.validate() == true) Navigator.pop(ctx, true);
    }

    final accepted = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
              scrollable: true,
              title: const Text('本机身份', style: heading),
              content: SizedBox(
                  width: 380,
                  child: Column(
                      mainAxisSize: MainAxisSize.min,
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        TextFormField(
                            key: field,
                            initialValue: name,
                            maxLength: 40,
                            autovalidateMode:
                                AutovalidateMode.onUserInteraction,
                            validator: (value) {
                              final text = value?.trim() ?? '';
                              if (text.isEmpty) return '请输入设备名称';
                              if (text.runes.length > 40 ||
                                  RegExp(r'[\x00-\x1F\x7F-\x9F\u200B-\u200F\u2028-\u202E\u2066-\u2069\uFEFF]')
                                      .hasMatch(text)) {
                                return '请使用最多 40 个可见字符';
                              }
                              return null;
                            },
                            onFieldSubmitted: (_) => save(ctx),
                            onChanged: (v) => name = v.trim(),
                            decoration:
                                const InputDecoration(labelText: '显示名称')),
                        gap,
                        Text('设备标识', style: small),
                        gap,
                        SelectableText(current['id'], style: tiny),
                        TextButton.icon(
                            onPressed: () => copy(current['id']),
                            icon: const Icon(Icons.copy_rounded, size: 16),
                            label: const Text('复制标识')),
                        Text('更名不会改变设备身份，下次连接时显示新名称。', style: tiny)
                      ])),
              actions: [
                TextButton(
                    onPressed: () => Navigator.pop(ctx),
                    child: const Text('取消')),
                FilledButton(
                    onPressed: () => save(ctx), child: const Text('保存'))
              ],
            ));
    if (accepted == true && mounted && name != current['name'])
      await act({'op': 'rename', 'name': name});
  }

  Future<void> offer({bool trustedOnly = false}) async {
    if (_offering || _busy || !online) return;
    change(() => _offering = true);
    try {
      final info = await widget.dispatch({'op': 'interfaces'});
      if (!mounted) return;
      final ips = (info['ips'] as List? ?? const []).cast<String>();
      if (info['ok'] != true || ips.isEmpty) {
        note(info['error'] ?? '没有可用的本机网卡');
        return;
      }
      final ok = await portDialog(
          ips: ips, names: info['names'] as Data?, trustedOnly: trustedOnly);
      if (ok && mounted && !trustedOnly && host?['invite'] != null) {
        await copy(host!['invite'], result: '邀请已复制，5 分钟内有效');
      }
    } catch (_) {
      note('未能读取本机地址，请刷新后重试');
    } finally {
      change(() => _offering = false);
    }
  }

  Future<bool> portDialog(
      {List<String>? ips,
      Data? names,
      bool trustedOnly = false,
      Data? link}) async {
    assert((ips != null) != (link != null));
    final saved = (summary?['reopen'] as String?)?.split(':');
    String? ip =
        ips?.contains(saved?.first) == true ? saved?.first : ips?.first;
    final share = ips != null;
    bool reopen = saved != null;
    String port = share ? saved?.last ?? '41866' : '0';
    String? errorText;
    bool sending = false, occupied = false, expired = false;
    int field = 0;
    final ok = await showDialog<bool>(
        context: context,
        builder: (ctx) => StatefulBuilder(builder: (ctx, local) {
              void clearError() {
                errorText = null;
                occupied = false;
              }

              Future<void> submit({bool auto = false}) async {
                if (sending || expired) return;
                final value = auto ? '0' : port.trim();
                final n = RegExp(r'^[0-9]{1,5}$').hasMatch(value)
                    ? int.tryParse(value)
                    : null;
                if (n == null || n != 0 && (n < 1024 || n > 65535)) {
                  local(() => errorText = '请输入 1024 – 65535，或 0 自动分配');
                  return;
                }
                local(() {
                  sending = true;
                  clearError();
                  if (auto) {
                    port = '0';
                    field++;
                  }
                });
                Data? failure;
                final saved = await act(
                    share
                        ? {
                            'op': 'listen',
                            'ip': ip,
                            'reopen': reopen,
                            'port': n,
                            'trusted_only': trustedOnly
                          }
                        : {...command('map', link!), 'port': n},
                    done: !share
                        ? '本机状态映射已就绪'
                        : trustedOnly
                            ? '已允许互信设备接入'
                            : null,
                    onFailure: (v) => failure = v);
                if (!ctx.mounted) return;
                if (saved) {
                  Navigator.pop(ctx, true);
                  return;
                }
                local(() {
                  sending = false;
                  final code = failure?['code'];
                  occupied = n != 0 && code == 'port_unavailable';
                  expired = const {
                    'session_ended',
                    'stale_session',
                    'session_missing',
                    'mapping_exists'
                  }.contains(code);
                  errorText = failure?['error'] ?? '请刷新状态后重试';
                });
              }

              return PopScope(
                  canPop: !sending,
                  child: AlertDialog(
                    scrollable: true,
                    insetPadding: const EdgeInsets.symmetric(
                        horizontal: 20, vertical: 24),
                    title: Text(
                        trustedOnly
                            ? '允许互信设备接入'
                            : share
                                ? '创建邀请'
                                : '映射协作状态',
                        style: heading),
                    content: SizedBox(
                        width: 385,
                        child: Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              if (share) ...[
                                DropdownButtonFormField<String>(
                                    value: ip,
                                    isExpanded: true,
                                    decoration: const InputDecoration(
                                        labelText: '允许接入的本机地址'),
                                    items: [
                                      for (final a in ips)
                                        DropdownMenuItem(
                                            value: a,
                                            child: Text(
                                                a == '127.0.0.1'
                                                    ? '$a · 仅本机'
                                                    : names?[a] == null
                                                        ? a
                                                        : '$a · ${names![a]}',
                                                overflow:
                                                    TextOverflow.ellipsis))
                                    ],
                                    onChanged: sending
                                        ? null
                                        : (a) => local(() {
                                              ip = a;
                                              clearError();
                                            })),
                                const SizedBox(height: 18),
                              ],
                              TextFormField(
                                  key: ValueKey('port-input-$field'),
                                  initialValue: port,
                                  readOnly: sending || expired,
                                  onChanged: (v) {
                                    port = v;
                                    if (errorText != null) local(clearError);
                                  },
                                  onFieldSubmitted: (_) => submit(),
                                  keyboardType: TextInputType.number,
                                  decoration: InputDecoration(
                                      labelText: share ? '接入端口' : '本地端口',
                                      errorText: errorText,
                                      errorMaxLines: 4,
                                      helperText: '0 表示自动分配')),
                              if (occupied && !trustedOnly)
                                TextButton.icon(
                                    key: const ValueKey('retry_auto'),
                                    onPressed: () => submit(auto: true),
                                    icon: const Icon(Icons.refresh_rounded,
                                        size: 16),
                                    label: const Text('改用自动端口重试')),
                              if (share)
                                CheckboxListTile(
                                  key: const ValueKey('reopen'),
                                  contentPadding: EdgeInsets.zero,
                                  dense: true,
                                  value: reopen,
                                  title: Text('下次手动打开时允许互信设备接入', style: small),
                                  controlAffinity:
                                      ListTileControlAffinity.leading,
                                  onChanged: sending
                                      ? null
                                      : (value) =>
                                          local(() => reopen = value == true),
                                ),
                              gap,
                              Text(
                                  share
                                      ? (ip == '127.0.0.1'
                                          ? '仅限本机测试，其他机器无法接入。'
                                          : trustedOnly
                                              ? '请沿用已登记的地址和端口。更换地址或端口时，请创建新邀请更新记录。'
                                              : '使用固定端口方便下次重连。确认后复制一次性邀请。')
                                      : '映射至本机 127.0.0.1，只读查看当前设备的协作状态。断开后自动释放。',
                                  style: tiny),
                            ])),
                    actions: [
                      TextButton(
                          onPressed: sending ? null : () => Navigator.pop(ctx),
                          child: Text(expired ? '关闭' : '取消')),
                      if (!expired)
                        FilledButton(
                            key: const ValueKey('confirm_port'),
                            onPressed: sending ? null : () => submit(),
                            child: Text(sending
                                ? '正在处理…'
                                : trustedOnly
                                    ? '确认接入'
                                    : share
                                        ? '创建并复制'
                                        : '创建映射'))
                    ],
                  ));
            }));
    return ok == true;
  }

  Future<void> pause() async {
    if (links.any((l) => l['direction'] == 'in' && _active(l)) &&
        !await _confirm('暂停本机接入？', '本机接收的会话将结束并释放映射。主动加入的协作继续运行。', '暂停接入'))
      return;
    await act({'op': 'pause'});
  }

  Future<void> disconnect(Data l) async {
    if (l['board'] != null &&
        !await _confirm('断开协作？', '将同时关闭这条会话的本机状态映射。', '断开')) return;
    await act(command('disconnect', l));
  }

  Future<void> reconnect(String id) async {
    if (await act({'op': 'reconnect', 'id': id}) && mounted)
      selectTab(0, device: id);
  }

  Future<void> forget(Data p) async {
    if (await _confirm('撤销互信？',
        '${p['name']} · ${shortId(p['id'])}\n该设备当前的协作和映射将结束。再次协作需要新邀请。', '撤销互信',
        critical: true)) {
      await act({'op': 'revoke', 'id': p['id']}, done: '互信已撤销');
    }
  }

  Future<void> newMap(Data l, {bool automatic = false}) async {
    if (_busy || !online) return;
    if (automatic) {
      await act({...command('map', l), 'port': 0}, done: '本机状态映射已就绪');
    } else {
      await portDialog(link: l);
    }
  }

  Future<void> closeExternal(Data t) async {
    if (_closingExternal || _loadingExternal || !online) return;
    if (!await _confirm(
        '关闭 GeodomDesk 映射？',
        '入口 ${t['device_id']} 的 ${t['local_host']}:${t['local_port']} 将停止转发，正在使用该端口的连接会中断。',
        '关闭映射',
        critical: true)) return;
    final keys = [
      'device_id',
      'tunnel_id',
      'owner_pid',
      'local_host',
      'local_port',
      'remote_host',
      'remote_port',
      'private_stream'
    ];
    if (_closingExternal || _loadingExternal || !online) return;
    change(() => _closingExternal = true);
    try {
      final result = await widget.dispatch({
        'op': 'native_close',
        'mapping': {for (final key in keys) key: t[key]}
      });
      if (mounted)
        note(result['ok'] == true
            ? '已核对，该条映射已不在列表中'
            : result['error'] ?? '请刷新映射列表核对结果');
    } catch (_) {
      note('关闭结果未知，正在重新核对列表');
    } finally {
      change(() => _closingExternal = false);
      if (mounted) await loadExternal(force: true);
    }
  }
}
