enum CmSessionKind { interactive, terminal, tunnel }

typedef CmConnectionState = ({
  int id,
  bool authorized,
  CmSessionKind kind,
  bool disconnected,
});

// Ordered by urgency. A terminal must never displace an approval.
enum CmAttentionLevel { none, taskbar, connection, approval }

typedef CmAttentionRequest = ({CmAttentionLevel level, int? clientId});

bool hasOnlyAuthorizedCmTunnels(Iterable<CmConnectionState> connections) {
  var hasTunnel = false;
  for (final connection in connections) {
    if (connection.disconnected) continue;
    if (!connection.authorized || connection.kind != CmSessionKind.tunnel) {
      return false;
    }
    hasTunnel = true;
  }
  return hasTunnel;
}

class CmAttention {
  CmAttention({this.terminalInTaskbar = false});

  final bool terminalInTaskbar;
  final _authorization = <int, bool>{};
  bool _terminalActive = false;

  CmAttentionLevel presentation(CmConnectionState connection) {
    if (connection.disconnected) return CmAttentionLevel.none;
    if (!connection.authorized) return CmAttentionLevel.approval;
    if (connection.kind == CmSessionKind.tunnel) return CmAttentionLevel.none;
    if (connection.kind == CmSessionKind.terminal && terminalInTaskbar) {
      return CmAttentionLevel.taskbar;
    }
    return CmAttentionLevel.connection;
  }

  bool get hasPendingApproval => _authorization.containsValue(false);

  bool selectOnArrival(CmConnectionState connection) {
    final level = presentation(connection);
    return level == CmAttentionLevel.approval ||
        (level == CmAttentionLevel.connection && !hasPendingApproval);
  }

  int? pendingApproval(Iterable<CmConnectionState> connections) {
    for (final connection in connections) {
      if (presentation(connection) == CmAttentionLevel.approval) {
        return connection.id;
      }
    }
    return null;
  }

  // Window actions are queued. Recheck the live tabs before selecting one.
  int? taskbarTarget(Iterable<CmConnectionState> connections) {
    int? target;
    for (final connection in connections) {
      final level = presentation(connection);
      if (level.index >= CmAttentionLevel.connection.index) return null;
      if (level == CmAttentionLevel.taskbar) target ??= connection.id;
    }
    return target;
  }

  CmAttentionRequest update(Iterable<CmConnectionState> connections) {
    final current = <int, bool>{};
    var terminalActive = false;
    var level = CmAttentionLevel.none;
    int? clientId;
    for (final connection in connections) {
      if (connection.disconnected) continue;
      final previous = _authorization[connection.id];
      current[connection.id] = connection.authorized;
      final next = presentation(connection);
      if (next == CmAttentionLevel.taskbar) {
        terminalActive = true;
        // Concurrent commands share one taskbar button and keep separate tabs.
        if (_terminalActive) continue;
      }
      // A pending request becoming authorized already has a visible card.
      if (previous == connection.authorized || previous == false) continue;
      if (next.index > level.index) {
        level = next;
        clientId = connection.id;
      }
    }
    _authorization
      ..clear()
      ..addAll(current);
    _terminalActive = terminalActive;
    // A later authorized session must not replace an outstanding decision.
    if (hasPendingApproval && level != CmAttentionLevel.approval) {
      return (level: CmAttentionLevel.none, clientId: null);
    }
    return (level: level, clientId: clientId);
  }
}
