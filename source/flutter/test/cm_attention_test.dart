import 'package:flutter_hbb/models/cm_attention.dart';
import 'package:flutter_test/flutter_test.dart';

CmConnectionState connection(
  int id, {
  bool authorized = true,
  bool portForward = true,
  bool disconnected = false,
}) =>
    (
      id: id,
      authorized: authorized,
      portForward: portForward,
      disconnected: disconnected,
    );

void main() {
  test('authorized TCP tunnels stay in the background on startup and refresh',
      () {
    final attention = CmAttention();
    expect(attention.update([connection(1)]).level, CmAttentionLevel.none);
    expect(attention.update([connection(1), connection(2)]).level,
        CmAttentionLevel.none);
    expect(attention.update([connection(3)]).level, CmAttentionLevel.none);
  });

  test('a TCP approval is presented once and its success stays in place', () {
    final attention = CmAttention();
    final pending = connection(1, authorized: false);
    expect(attention.update([pending]),
        (level: CmAttentionLevel.approval, clientId: 1));
    expect(attention.update([pending, connection(2)]).level,
        CmAttentionLevel.none);
    expect(attention.update([connection(1), connection(2)]).level,
        CmAttentionLevel.none);
  });

  test('the actionable approval is selected when the snapshot arrives', () {
    final attention = CmAttention();
    expect(
        attention.update([
          connection(1, portForward: false),
          connection(2, authorized: false),
          connection(3, authorized: false),
        ]),
        (level: CmAttentionLevel.approval, clientId: 2));
  });

  test('an authorized interactive connection retains its normal presentation',
      () {
    final attention = CmAttention();
    final interactive = connection(1, portForward: false);
    expect(attention.update([interactive]),
        (level: CmAttentionLevel.connection, clientId: 1));
    expect(attention.update([interactive, connection(2)]).level,
        CmAttentionLevel.none);
  });

  test('a new approval can appear after a disconnect or authorization change',
      () {
    final attention = CmAttention();
    final pending = connection(1, authorized: false);
    expect(attention.update([connection(1)]).level, CmAttentionLevel.none);
    expect(attention.update([pending]).level, CmAttentionLevel.approval);
    expect(attention.update([connection(1, disconnected: true)]).level,
        CmAttentionLevel.none);
    expect(attention.update([pending]).level, CmAttentionLevel.approval);
  });

  test('dismissal can keep authorized TCP tunnels running', () {
    final gone = connection(3, portForward: false, disconnected: true);
    expect(hasOnlyAuthorizedCmTunnels([connection(1), connection(2), gone]),
        isTrue);
    expect(hasOnlyAuthorizedCmTunnels([gone]), isFalse);
  });

  test('interactive connections and pending approvals use normal close', () {
    final tunnel = connection(1);
    expect(
        hasOnlyAuthorizedCmTunnels([tunnel, connection(2, portForward: false)]),
        isFalse);
    expect(
        hasOnlyAuthorizedCmTunnels([tunnel, connection(2, authorized: false)]),
        isFalse);
  });
}
