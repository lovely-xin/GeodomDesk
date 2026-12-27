part of 'main.dart';

extension Devices on _WorkspaceState {
  static final _spaces = RegExp(r'\s+');
  String _normalized(String value) =>
      value.toLowerCase().replaceAll(_spaces, '');

  // Device cards and quick connect share a single ordering per snapshot.
  List<Data> get orderedPeers => _orderedPeers ??= _sortPeers();

  List<Data> _sortPeers() {
    final live = links.where(_active).map((l) => l['id']).toSet();
    int rank(Data p) => p['revocation_pending'] == true
        ? -1
        : live.contains(p['id'])
            ? 0
            : p['online'] == true
                ? 1
                : p['online'] == false
                    ? 3
                    : 2;
    return peers.toList()
      ..sort((a, b) {
        final byStatus = rank(a) - rank(b);
        if (byStatus != 0) return byStatus;
        final byName = (a['name'] as String).compareTo(b['name']);
        return byName != 0 ? byName : (a['id'] as String).compareTo(b['id']);
      });
  }

  Iterable<Data> _matched(String needle) => orderedPeers.where((p) => [
        p['id'],
        p['name'],
        p['addr'],
        p['os']
      ].whereType<String>().any((v) => _normalized(v).contains(needle)));

  void clearSearch() {
    change(filter.clear);
    if (scroll.hasClients && scroll.offset > 0) scroll.jumpTo(0);
  }

  void _openMatch(String input) {
    if (_busy || !online) return;
    final needle = _normalized(input);
    if (needle.isEmpty) return;
    final matches = _matched(needle).take(2).toList();
    if (matches.length != 1) {
      note(matches.isEmpty ? '没有匹配的设备' : '找到多台设备，请选择一台或继续输入');
      searchFocus.requestFocus();
      return;
    }
    final p = matches.single;
    if (p['revocation_pending'] == true) {
      note('请先重试撤销');
    } else if (links.any((l) => l['id'] == p['id'] && _active(l))) {
      selectTab(0, device: p['id']);
    } else if (p['addr'] != null) {
      unawaited(reconnect(p['id']));
    } else {
      note(host == null ? '请先允许接入，再由对方发起连接' : '请由对方发起连接');
    }
  }

  ({List<Widget> header, int count, Widget Function(int) row}) devices() {
    final needle = _normalized(filter.text);
    final live = {
      for (final l in links)
        if (_active(l)) l['id']: l
    };
    final shown = needle.isEmpty ? orderedPeers : _matched(needle).toList();
    final match = needle.isNotEmpty && shown.length == 1 ? shown.first : null;
    final open = match != null && live.containsKey(match['id']);
    return (
      header: <Widget>[
        TextField(
            key: const ValueKey('device_search'),
            controller: filter,
            focusNode: searchFocus,
            autocorrect: false,
            enableSuggestions: false,
            onChanged: (_) {
              if (scroll.hasClients && scroll.offset > 0) scroll.jumpTo(0);
              change(() {});
            },
            onSubmitted: _openMatch,
            textInputAction: TextInputAction.search,
            decoration: InputDecoration(
                hintText: '搜索设备、标识、系统或地址',
                prefixIcon:
                    Icon(Icons.search_rounded, color: colors.onSurfaceVariant),
                suffixIcon: filter.text.isEmpty
                    ? null
                    : IconButton(
                        tooltip: '清空',
                        onPressed: clearSearch,
                        icon: const Icon(Icons.close_rounded, size: 18)))),
        const SizedBox(height: 12),
        Wrap(
            spacing: 14,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Text(
                  needle.isEmpty
                      ? '共 ${peers.length} 台 · ${peers.where((p) => live[p['id']]?['phase'] == 'ready' || !live.containsKey(p['id']) && p['online'] == true).length} 台在线'
                      : '匹配 ${shown.length} / ${peers.length} 台',
                  style: small),
              if (match != null &&
                  match['revocation_pending'] != true &&
                  (open || match['addr'] != null))
                Text(open ? '回车查看协作' : '回车连接', style: tiny)
              else if (MediaQuery.sizeOf(context).width >= 600)
                Text('Ctrl + F 搜索', style: tiny),
            ]),
        const SizedBox(height: 16),
        if (shown.isEmpty)
          Panel(Column(children: [
            const SizedBox(height: 14),
            Glyph(peers.isEmpty
                ? Icons.verified_user_outlined
                : Icons.search_off_rounded),
            gap,
            Text(peers.isEmpty ? '还没有互信设备' : '没有匹配的设备', style: heading),
            gap,
            if (peers.isEmpty)
              OutlinedButton(
                  onPressed: () => selectTab(0), child: const Text('前往协作'))
            else
              TextButton(onPressed: clearSearch, child: const Text('清除搜索')),
            const SizedBox(height: 12),
          ])),
      ],
      count: shown.length,
      row: (i) {
        final p = shown[i];
        return Padding(
            key: ValueKey('peer-${p['id']}'),
            padding: const EdgeInsets.only(bottom: 12),
            child: devicePanel(p, live[p['id']]));
      }
    );
  }

  Widget devicePanel(Data peer, Data? current) {
    final phase = current?['phase'] as String?;
    final blocked = peer['revocation_pending'] == true;
    final status = blocked
        ? '撤销待保存'
        : phase != null
            ? _phases[phase] ?? '连接中'
            : peer['online'] == true
                ? '在线'
                : peer['online'] == false
                    ? '暂不可达'
                    : peer['addr'] == null
                        ? '等待接入'
                        : '待确认';
    return Panel(
        Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          identity(peer,
              detail: peer['addr'] ?? '由对方发起连接',
              tail: BadgeText(status,
                  color: blocked
                      ? colors.error
                      : phase != null
                          ? _phaseColor(phase)
                          : peer['online'] == true
                              ? good
                              : colors.onSurfaceVariant)),
          gap,
          Wrap(runSpacing: 8, spacing: 10, children: [
            if (blocked)
              OutlinedButton(
                  onPressed: _busy
                      ? null
                      : () => act({'op': 'revoke', 'id': peer['id']},
                          done: '撤销已保存'),
                  child: const Text('重试撤销'))
            else if (current != null)
              OutlinedButton(
                  onPressed: () => selectTab(0, device: peer['id']),
                  child: Text(phase == 'pending' && current['direction'] == 'in'
                      ? '查看申请'
                      : '查看协作'))
            else if (peer['addr'] != null)
              FilledButton(
                  onPressed: _busy ? null : () => reconnect(peer['id']),
                  child: const Text('连接'))
            else if (host == null)
              OutlinedButton(
                  onPressed: _offering || _busy
                      ? null
                      : () => offer(trustedOnly: true),
                  child: const Text('允许接入')),
            if (!blocked)
              TextButton(
                  onPressed: _busy ? null : () => forget(peer),
                  child: Text('撤销互信', style: TextStyle(color: colors.error))),
          ])
        ]),
        inset: 17);
  }

  List<Widget> mappings() {
    final eligible =
        links.where((l) => l['phase'] == 'ready' || l['board'] != null);
    final tunnels = (external?['tunnels'] as List? ?? const []).cast<Data>();
    return [
      const Text('本机状态映射', style: heading),
      const SizedBox(height: 5),
      Text('使用当前互信。映射只提供对方的协作状态，不开放系统终端。', style: small),
      const SizedBox(height: 13),
      if (eligible.isEmpty)
        Panel(Wrap(
            alignment: WrapAlignment.spaceBetween,
            crossAxisAlignment: WrapCrossAlignment.center,
            runSpacing: 12,
            spacing: 12,
            children: [
              Text('连接设备后即可创建映射', style: small),
              OutlinedButton(
                  onPressed: () => selectTab(0), child: const Text('前往协作')),
            ])),
      for (final l in eligible)
        Padding(
            key: rowKey(l),
            padding: const EdgeInsets.only(bottom: 12),
            child: boardPanel(l)),
      if (_loadingExternal || _closingExternal) ...[
        const SizedBox(height: 18),
        const LinearProgressIndicator(minHeight: 2)
      ],
      if (external?['installed'] == true || external?['ok'] == false) ...[
        const SizedBox(height: 23),
        const Text('GeodomDesk TCP 映射', style: heading),
        const SizedBox(height: 5),
        Text('来自本机 CLI，保留原有访问权限。退出 GeodomLink 不会关闭这些映射。', style: small),
        const SizedBox(height: 13),
        if (external?['ok'] == false)
          Panel(Text(external?['error'] ?? '读取映射失败',
              style: TextStyle(color: colors.error)))
        else if (tunnels.isEmpty)
          Panel(Text('当前没有 GeodomDesk 映射', style: small))
        else
          for (final t in tunnels)
            Padding(
                padding: const EdgeInsets.only(bottom: 12),
                child: nativePanel(t)),
      ],
    ];
  }

  Widget boardPanel(Data l) {
    final board = l['board'] as Data?;
    return Panel(
        Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          identity(l,
              tail: BadgeText(
                  board == null
                      ? '可映射'
                      : l['phase'] == 'ready'
                          ? '已映射'
                          : '恢复中',
                  color: board == null
                      ? colors.primary
                      : l['phase'] == 'ready'
                          ? good
                          : warn)),
          gap,
          if (board == null)
            Wrap(spacing: 8, runSpacing: 8, children: [
              FilledButton.icon(
                  onPressed: _busy ? null : () => newMap(l, automatic: true),
                  icon: const Icon(Icons.add_rounded, size: 17),
                  label: const Text('创建映射')),
              OutlinedButton(
                  onPressed: _busy ? null : () => newMap(l),
                  child: const Text('指定端口')),
            ])
          else ...[
            Text('${board['host']}:${board['port']}  →  协作状态',
                style:
                    const TextStyle(fontSize: 14, fontWeight: FontWeight.w600)),
            gap,
            Wrap(spacing: 8, runSpacing: 8, children: [
              OutlinedButton.icon(
                  onPressed: l['phase'] == 'ready'
                      ? () => copy(board['url'], result: '已复制仅本机可用的链接')
                      : null,
                  icon: const Icon(Icons.content_copy_rounded, size: 16),
                  label: const Text('复制本机链接')),
              TextButton(
                  onPressed: () => act({
                        ...command('unmap', l),
                        'port': board['port'],
                        if (board['mapping_id'] != null)
                          'mapping_id': board['mapping_id']
                      }, done: '本机状态映射已关闭'),
                  child: Text('关闭映射', style: TextStyle(color: colors.error)))
            ]),
          ]
        ]),
        border:
            _selectedDevice == l['id'] ? colors.primary : colors.outlineVariant,
        inset: 17);
  }

  Widget nativePanel(Data t) {
    final state = t['state'];
    final ok = state == 'active' || state == 'listening';
    final private = t['private_stream'] == true;
    final readOnly = t['read_only'] == true;
    final address = private ? '专用数据流' : '${t['local_host']}:${t['local_port']}';
    final path = t['relay'] == true
        ? '中继'
        : t['direct'] == true
            ? '直连'
            : '路径未报告';
    return Panel(
        Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Wrap(
              runSpacing: 8,
              crossAxisAlignment: WrapCrossAlignment.center,
              spacing: 12,
              children: [
                Text('入口设备 ${t['device_id']}', style: heading),
                if (readOnly) BadgeText('指定服务器 · 仅查看', color: colors.primary),
                BadgeText(
                    switch (state) {
                      'active' => '使用中',
                      'listening' => '监听中',
                      'closed' => '已关闭',
                      _ => '无响应'
                    },
                    color: ok ? good : warn),
              ]),
          gap,
          Text('$address  →  ${t['remote_host']}:${t['remote_port']}',
              style:
                  const TextStyle(fontSize: 14, fontWeight: FontWeight.w600)),
          const SizedBox(height: 4),
          Text('$path · 活动连接 ${t['active_connections'] ?? '未知'}', style: tiny),
          if (readOnly) Text('映射编号 ${t['tunnel_id']}', style: tiny),
          if (ok && !private && !readOnly) ...[
            gap,
            Wrap(runSpacing: 8, spacing: 8, children: [
              OutlinedButton.icon(
                  onPressed: () => copy(address),
                  icon: const Icon(Icons.copy_rounded, size: 16),
                  label: const Text('复制地址')),
              TextButton(
                  onPressed: _closingExternal || _loadingExternal
                      ? null
                      : () => closeExternal(t),
                  child: Text('关闭映射', style: TextStyle(color: colors.error))),
            ])
          ],
        ]),
        inset: 17);
  }
}
