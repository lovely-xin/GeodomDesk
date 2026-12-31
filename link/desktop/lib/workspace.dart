part of 'main.dart';

const _phases = {
  'connecting': '连接中',
  'pending': '等待确认',
  'ready': '已连接',
  'recovering': '恢复中',
  'closed': '已断开',
  'rejected': '已拒绝',
  'revoked': '已撤销',
  'expired': '已过期',
  'failed': '连接失败'
};
const _signals = {
  'available': '已就绪',
  'need_help': '需要协助',
  'received': '已收到',
  'finished': '已完成'
};
bool _active(Data l) =>
    const ['connecting', 'pending', 'ready', 'recovering'].contains(l['phase']);

extension Home on _WorkspaceState {
  Color _phaseColor(String p) => switch (p) {
        'ready' => good,
        'recovering' || 'pending' => warn,
        'failed' || 'rejected' || 'revoked' => colors.error,
        'closed' || 'expired' => colors.onSurfaceVariant,
        _ => colors.primary
      };

  List<Widget> overview(bool compact) {
    final open = links
        .where((l) =>
            _active(l) && !(l['direction'] == 'in' && l['phase'] == 'pending'))
        .toList();
    final ended = links
        .where((l) => !_active(l) && !_hidden.contains(_recordKey(l)))
        .toList()
      ..sort((a, b) {
        final byAge = ((a['last_seen'] as int?) ?? 0)
            .compareTo((b['last_seen'] as int?) ?? 0);
        return byAge != 0 ? byAge : (a['id'] as String).compareTo(b['id']);
      });
    final activeIds = links.where(_active).map((l) => l['id']).toSet();
    final quick = open.isEmpty
        ? orderedPeers
            .where((p) =>
                p['revocation_pending'] != true &&
                p['addr'] != null &&
                !activeIds.contains(p['id']))
            .take(compact ? 2 : 3)
            .toList()
        : <Data>[];
    final quickIds = quick.map((p) => p['id']).toSet();
    final endedOnly = open.isEmpty && quick.isEmpty && ended.isNotEmpty;
    Widget clearEnded() => ended.length < 2
        ? const SizedBox.shrink()
        : TextButton(
            onPressed: () => change(() {
                  _hidden.addAll(ended.map(_recordKey));
                  _expandHistory = false;
                  if (scroll.hasClients) scroll.jumpTo(0);
                }),
            child: const Text('清除记录'));
    return [
      LayoutBuilder(builder: (context, c) {
        final left = sharePanel(wide: c.maxWidth >= 650), right = joinPanel();
        if (c.maxWidth < 650)
          return Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [left, const SizedBox(height: 14), right]);
        return IntrinsicHeight(
            child: Row(
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
              Expanded(child: left),
              const SizedBox(width: 16),
              Expanded(child: right)
            ]));
      }),
      const SizedBox(height: 27),
      Row(children: [
        Expanded(
            child: Text(
                endedOnly
                    ? '已结束'
                    : quick.isNotEmpty
                        ? '快速连接'
                        : '当前协作',
                style: heading)),
        if (endedOnly)
          clearEnded()
        else if (peers.isNotEmpty)
          TextButton.icon(
              onPressed: () => selectTab(1),
              label: const Text('互信设备'),
              icon: const Icon(Icons.chevron_right_rounded),
              iconAlignment: IconAlignment.end)
      ]),
      const SizedBox(height: 13),
      if (quick.isNotEmpty)
        Panel(
            Column(children: [
              for (final p in quick) ...[
                if (p != quick.first)
                  const Padding(
                      padding: EdgeInsets.symmetric(vertical: 12),
                      child: Divider()),
                identity(p,
                    detail: p['addr'],
                    tail: Wrap(
                        spacing: 10,
                        runSpacing: 6,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          if (p['online'] != null)
                            BadgeText(p['online'] == true ? '在线' : '暂不可达',
                                color: p['online'] == true
                                    ? good
                                    : colors.onSurfaceVariant),
                          OutlinedButton(
                              key: ValueKey('quick-${p['id']}'),
                              onPressed:
                                  _busy ? null : () => reconnect(p['id']),
                              child: const Text('连接')),
                        ]))
              ]
            ]),
            inset: 17)
      else if (open.isEmpty && ended.isEmpty)
        Panel(Padding(
            padding: const EdgeInsets.symmetric(vertical: 24),
            child: Column(children: [
              const Glyph(Icons.hub_outlined, size: 49),
              const SizedBox(height: 13),
              const Text('暂无协作连接',
                  style: TextStyle(fontWeight: FontWeight.w600, fontSize: 15)),
              const SizedBox(height: 5),
              Text(
                  peers.isEmpty
                      ? '创建邀请，或粘贴另一台设备发来的邀请。'
                      : '在互信设备中选择已登记的设备，即可再次连接。',
                  style: small,
                  textAlign: TextAlign.center),
            ]))),
      for (final link in open)
        Padding(
            key: rowKey(link),
            padding: const EdgeInsets.only(bottom: 12),
            child: sessionPanel(link)),
      if (!endedOnly && ended.isNotEmpty) ...[
        const SizedBox(height: 16),
        Row(children: [
          const Expanded(child: Text('已结束', style: heading)),
          clearEnded()
        ]),
        const SizedBox(height: 10),
      ],
      if (ended.length > 3)
        Align(
            alignment: Alignment.centerLeft,
            child: TextButton.icon(
                onPressed: () => change(() => _expandHistory = !_expandHistory),
                icon: Icon(
                    _expandHistory ? Icons.expand_less : Icons.expand_more,
                    size: 18),
                label: Text(
                    _expandHistory ? '只看最近 3 条' : '查看全部 ${ended.length} 条记录'))),
      for (final link in _expandHistory ? ended : ended.take(3))
        Padding(
            key: rowKey(link),
            padding: const EdgeInsets.only(bottom: 12),
            child: sessionPanel(link, quick: quickIds.contains(link['id']))),
    ];
  }

  Widget sharePanel({required bool wide}) {
    final h = host;
    final issuing = h?['invite'] != null;
    final known = peers.any((p) => p['revocation_pending'] != true);
    final secs = (h?['seconds'] ?? 0) as int;
    final remain = '${secs ~/ 60}:${(secs % 60).toString().padLeft(2, '0')}';
    return Container(
        clipBehavior: Clip.antiAlias,
        decoration: const BoxDecoration(
            gradient: LinearGradient(
                colors: [Color(0xff162e54), Color(0xff194b97)],
                begin: Alignment.bottomLeft,
                end: Alignment.topRight),
            borderRadius: radius),
        child: Stack(children: [
          const Positioned(
              right: 12,
              top: 6,
              width: 135,
              height: 82,
              child: IgnorePointer(child: CustomPaint(painter: LinkArt()))),
          Padding(
              padding: const EdgeInsets.all(21),
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(h == null ? (known ? '本机接入' : '发起协作') : '允许接入',
                        style: heading.copyWith(color: Colors.white)),
                    const SizedBox(height: 32),
                    Text(
                        h == null
                            ? (known ? '允许接入后，互信设备可直接重连。' : '创建一次性邀请，发给协作方。')
                            : h['addr'],
                        style: const TextStyle(
                            color: Color(0xffd1e4ff),
                            fontSize: 14,
                            height: 1.55)),
                    const SizedBox(height: 5),
                    Text(
                        h == null
                            ? (known
                                ? '新设备需使用邀请，首次接入由你确认。'
                                : '收到申请后，核对设备并选择授权时长。')
                            : issuing
                                ? '邀请剩余 $remain · 仅供一台设备使用'
                                : !known
                                    ? '当前没有有效邀请，可创建新邀请。'
                                    : summary?['reopen'] == h['addr']
                                        ? '已记住地址，打开程序即可接入。'
                                        : '已互信的设备可以重新接入。',
                        style: const TextStyle(
                            color: Color(0xffc6daf8),
                            fontSize: 13,
                            height: 1.4)),
                    const SizedBox(height: 22),
                    if (wide) const Spacer(),
                    Wrap(
                        spacing: 6,
                        runSpacing: 8,
                        crossAxisAlignment: WrapCrossAlignment.center,
                        children: [
                          if (h == null && known)
                            FilledButton.icon(
                                key: const ValueKey('allow_trusted'),
                                onPressed: _offering || _busy
                                    ? null
                                    : () => offer(trustedOnly: true),
                                style: FilledButton.styleFrom(
                                    backgroundColor: Colors.white,
                                    foregroundColor: const Color(0xff154793)),
                                icon: const Icon(Icons.verified_user_outlined,
                                    size: 18),
                                label: const Text('允许互信接入')),
                          FilledButton.icon(
                              style: FilledButton.styleFrom(
                                  backgroundColor: h == null && known
                                      ? const Color(0x26ffffff)
                                      : Colors.white,
                                  foregroundColor: h == null && known
                                      ? Colors.white
                                      : const Color(0xff154793),
                                  padding: const EdgeInsets.symmetric(
                                      horizontal: 15)),
                              key: const ValueKey('offer'),
                              onPressed: _busy || _offering
                                  ? null
                                  : () async {
                                      if (h == null) {
                                        await offer();
                                        return;
                                      }
                                      if (issuing) {
                                        await copy(h['invite'],
                                            result: '邀请已复制，待对方加入');
                                        return;
                                      }
                                      if (await act({'op': 'renew_invite'}) &&
                                          host?['invite'] != null) {
                                        await copy(host!['invite'],
                                            result: '已生成并复制新邀请');
                                      }
                                    },
                              icon: Icon(
                                  issuing ? Icons.copy_rounded : Icons.add,
                                  size: 19),
                              label: Text(h == null
                                  ? '创建邀请'
                                  : issuing
                                      ? '复制邀请'
                                      : '新邀请')),
                          if (issuing)
                            TextButton(
                                onPressed: _busy
                                    ? null
                                    : () => act({'op': 'cancel_invite'},
                                        done: '邀请已失效，现有连接不受影响'),
                                style: TextButton.styleFrom(
                                    foregroundColor: Colors.white),
                                child: const Text('取消邀请')),
                          if (h != null || summary?['reopen'] != null)
                            TextButton(
                                style: TextButton.styleFrom(
                                    foregroundColor: Colors.white),
                                onPressed: _busy ? null : pause,
                                child: Text(h != null ? '暂停接入' : '忘记接入地址')),
                        ]),
                  ])),
        ]));
  }

  Widget joinPanel() => Panel(Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            const Text('加入协作', style: heading),
            const SizedBox(height: 15),
            TextField(
                key: const ValueKey('invite'),
                controller: invite,
                autocorrect: false,
                onChanged: (_) {
                  if (inviteError != null) change(() => inviteError = null);
                },
                maxLength: 2600,
                maxLengthEnforcement: MaxLengthEnforcement.none,
                enableSuggestions: false,
                obscureText: true,
                onSubmitted: (_) => join(),
                decoration: InputDecoration(
                    hintText: '粘贴对方的邀请',
                    counterText: '',
                    errorText: inviteError,
                    errorMaxLines: 3,
                    suffixIcon: IconButton(
                        tooltip: '从剪贴板粘贴',
                        onPressed: paste,
                        icon: Icon(Icons.content_paste_go_rounded,
                            size: 19, color: colors.onSurfaceVariant)))),
            const SizedBox(height: 7),
            InkWell(
                onTap: () => change(() => remember = !remember),
                borderRadius: BorderRadius.circular(7),
                child: Row(children: [
                  SizedBox(
                      width: 25,
                      height: 35,
                      child: Checkbox(
                          materialTapTargetSize:
                              MaterialTapTargetSize.shrinkWrap,
                          value: remember,
                          onChanged: (v) =>
                              change(() => remember = v ?? false))),
                  const SizedBox(width: 8),
                  Expanded(
                      child: Text(remember ? '长期互信，含协作状态映射' : '仅本次，含协作状态映射',
                          style: tiny)),
                ])),
            const SizedBox(height: 11),
            FilledButton.icon(
                key: const ValueKey('join'),
                onPressed: _busy ? null : join,
                label: const Text('加入协作'),
                icon: const Icon(Icons.arrow_forward_rounded, size: 18),
                iconAlignment: IconAlignment.end),
          ]));

  Future<void> paste() async {
    try {
      final item = await Clipboard.getData(Clipboard.kTextPlain);
      if (!mounted) return;
      final text = item?.text?.trim() ?? '';
      if (!text.startsWith('GL1.') || text.length >= 2600 || text.length <= 4) {
        note('剪贴板中没有可用的邀请');
        return;
      }
      change(() {
        inviteError = null;
        invite.text = text;
      });
    } catch (_) {
      note('请手动粘贴邀请');
    }
  }

  Future<void> join() async {
    if (_busy || !online) return;
    final code = invite.text.trim();
    if (!code.startsWith('GL1.') || code.length >= 2600 || code.length <= 4) {
      change(() => inviteError = '请粘贴完整的 GeodomLink 邀请');
      return;
    }
    String? id;
    final ok = await act({'op': 'join', 'code': code, 'remember': remember},
        onSuccess: (v) => id = v['id'] as String?,
        onFailure: (v) {
          if (invite.text.trim() == code)
            change(() => inviteError = v['error'] ?? '请检查邀请后重试');
        });
    if (!mounted || !ok || invite.text.trim() != code) return;
    change(() {
      invite.clear();
      inviteError = null;
    });
    if (tab == 0 && id != null) selectTab(0, device: id);
  }

  Widget approval(Data l) => Panel(
      Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
        Wrap(
            spacing: 8,
            runSpacing: 6,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              const Text('新的协作申请', style: heading),
              if (l['remaining_seconds'] is int)
                Text('剩余 ${l['remaining_seconds']} 秒', style: tiny),
            ]),
        gap,
        identity(l),
        gap,
        Text(
            l['requested'] == true
                ? '互信后，这台设备可在本机允许接入时重连并查看协作状态。'
                : '对方只申请本次协作和状态映射。',
            style: small),
        const SizedBox(height: 14),
        Wrap(
            spacing: 8,
            runSpacing: 8,
            alignment: WrapAlignment.end,
            children: [
              TextButton(
                  onPressed: _busy
                      ? null
                      : () =>
                          act({...command('decide', l), 'choice': 'reject'}),
                  child: Text('拒绝', style: TextStyle(color: colors.error))),
              OutlinedButton(
                  onPressed: _busy
                      ? null
                      : () => act({...command('decide', l), 'choice': 'once'}),
                  child: const Text('仅本次')),
              if (l['requested'] == true)
                FilledButton(
                    onPressed: _busy
                        ? null
                        : () =>
                            act({...command('decide', l), 'choice': 'trust'}),
                    child: const Text('同意并互信')),
            ]),
      ]),
      tint: colors.primaryContainer,
      border: colors.primary.withOpacity(.35));

  Widget identity(Data peer, {String? detail, Widget? tail}) =>
      LayoutBuilder(builder: (context, box) {
        final stacked = box.maxWidth < 390 ||
            MediaQuery.textScalerOf(context).scale(14) > 19;
        final header = Row(children: [
          Glyph(platformIcon(peer['os'])),
          const SizedBox(width: 12),
          Expanded(
              child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                Text(peer['name'] ?? '',
                    style: TextStyle(
                        color: colors.onSurface,
                        fontSize: 15.5,
                        fontWeight: FontWeight.w700),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis),
                Text('${platformFor(peer['os'])} · ${shortId(peer['id'])}',
                    style: tiny),
                if (detail != null) Text(detail, style: tiny),
              ])),
          IconButton(
              tooltip: '复制完整设备标识',
              onPressed: () => copy(peer['id']),
              icon: Icon(Icons.copy_rounded,
                  size: 16, color: colors.onSurfaceVariant)),
          if (tail != null && !stacked) tail,
        ]);
        if (!stacked || tail == null) return header;
        return Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [header, const SizedBox(height: 10), tail]);
      });

  Widget sessionPanel(Data l, {bool quick = false}) {
    final live = l['phase'] == 'ready';
    final phase = l['phase'] as String;
    final label = l['next'] == 'retry_revocation'
        ? '撤销待保存'
        : _phases[phase] ?? phase;
    final active = _active(l);
    final stats = [
      l['direction'] == 'in' ? '对方加入' : '我发起连接',
      if (l['endpoint'] != null)
        l['direction'] == 'in' ? '本机接入 ${l['endpoint']}' : l['endpoint'],
      if (l['remaining_seconds'] is int) '剩余 ${l['remaining_seconds']} 秒',
      if (live) l['permanent'] == true ? '长期互信' : '仅本次',
      if (live && l['rtt_ms'] != null) '${l['rtt_ms']} ms',
      if (live && l['last_seen'] is int)
        l['last_seen'] < 2 ? '刚刚响应' : '${l['last_seen']} 秒前响应'
    ].join('  ·  ');
    return Panel(
        Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          identity(l, tail: BadgeText(label, color: _phaseColor(phase))),
          gap,
          Text(stats, style: tiny),
          if ((l['message'] ?? '') != '')
            Padding(
                padding: const EdgeInsets.only(top: 7),
                child: Text(l['message'], style: small)),
          if (live && l['received'] != 'none')
            Padding(
                padding: const EdgeInsets.only(top: 9),
                child: Text('对方 · ${_signals[l['received']]}',
                    style:
                        TextStyle(color: good, fontWeight: FontWeight.w600))),
          const SizedBox(height: 12),
          Wrap(
              spacing: 8,
              runSpacing: 6,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                if (live)
                  PopupMenuButton<String>(
                      tooltip: '更新协作状态',
                      onSelected: (v) =>
                          act({...command('signal', l), 'value': v}),
                      itemBuilder: (_) => [
                            for (final option in _signals.entries)
                              PopupMenuItem(
                                  value: option.key, child: Text(option.value)),
                            const PopupMenuItem(
                                value: 'none', child: Text('清除状态'))
                          ],
                      child: Padding(
                          padding: const EdgeInsets.symmetric(vertical: 10),
                          child: Row(mainAxisSize: MainAxisSize.min, children: [
                            Text(_signals[l['sent']] ?? '发送状态',
                                style: TextStyle(
                                    color: colors.primary,
                                    fontWeight: FontWeight.w600)),
                            Icon(Icons.expand_more_rounded,
                                size: 18, color: colors.primary)
                          ]))),
                if (live)
                  OutlinedButton(
                      onPressed: () => selectTab(2, device: l['id']),
                      child: Text(l['board'] == null ? '端口映射' : '查看映射')),
                if (active)
                  TextButton(
                      onPressed: _busy ? null : () => disconnect(l),
                      child: Text(live ? '断开' : '取消',
                          style: TextStyle(color: colors.error))),
                if (!active) ...[
                  if (!quick &&
                      peers.any((p) =>
                          p['id'] == l['id'] &&
                          p['addr'] != null &&
                          p['revocation_pending'] != true))
                    OutlinedButton(
                        onPressed: _busy ? null : () => reconnect(l['id']),
                        child: const Text('重新连接')),
                  TextButton(
                      onPressed: () => change(() => _hidden.add(_recordKey(l))),
                      child: const Text('关闭记录')),
                ]
              ])
        ]),
        border:
            _selectedDevice == l['id'] ? colors.primary : colors.outlineVariant,
        inset: 17);
  }
}
