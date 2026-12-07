typedef CmConnectionState = ({
  int id,
  bool authorized,
  bool portForward,
  bool disconnected,
});

enum CmAttentionLevel { none, connection, approval }

typedef CmAttentionRequest = ({CmAttentionLevel level, int? clientId});

bool hasOnlyAuthorizedCmTunnels(Iterable<CmConnectionState> connections) {
  var hasTunnel = false;
  for (final connection in connections) {
    if (connection.disconnected) continue;
    if (!connection.authorized || !connection.portForward) return false;
    hasTunnel = true;
  }
  return hasTunnel;
}

class CmAttention {
  final _authorization = <int, bool>{};

  CmAttentionRequest update(Iterable<CmConnectionState> connections) {
    final current = <int, bool>{};
    var level = CmAttentionLevel.none;
    int? clientId;
    for (final connection in connections) {
      if (connection.disconnected) continue;
      final authorized = connection.authorized;
      final previous = _authorization[connection.id];
      current[connection.id] = authorized;
      if (!authorized &&
          previous != false &&
          level != CmAttentionLevel.approval) {
        level = CmAttentionLevel.approval;
        clientId = connection.id;
      } else if (authorized &&
          previous == null &&
          !connection.portForward &&
          level == CmAttentionLevel.none) {
        level = CmAttentionLevel.connection;
        clientId = connection.id;
      }
    }
    _authorization
      ..clear()
      ..addAll(current);
    return (level: level, clientId: clientId);
  }
}
