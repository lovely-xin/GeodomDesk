import 'package:flutter_hbb/models/cm_attention.dart';
import 'package:flutter_test/flutter_test.dart';

CmConnectionState connection(
  int id, {
  bool authorized = true,
  CmSessionKind kind = CmSessionKind.tunnel,
  bool disconnected = false,
}) =>
    (
      id: id,
      authorized: authorized,
      kind: kind,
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
          connection(1, kind: CmSessionKind.interactive),
          connection(2, authorized: false),
          connection(3, authorized: false),
        ]),
        (level: CmAttentionLevel.approval, clientId: 2));
  });

  test('an authorized interactive connection retains its normal presentation',
      () {
    final attention = CmAttention();
    final interactive = connection(1, kind: CmSessionKind.interactive);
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

  group('authorized Windows terminals', () {
    const terminal = CmSessionKind.terminal;
    final first = connection(1, kind: terminal);
    final second = connection(2, kind: terminal);
    final pending = connection(3, kind: terminal, authorized: false);
    final remote = connection(4, kind: CmSessionKind.interactive);
    const none = CmAttentionLevel.none;
    late CmAttention attention;

    setUp(() => attention = CmAttention(terminalInTaskbar: true));

    test('background tabs never take selection from the operator', () {
      expect(attention.selectOnArrival(first), isFalse);
      expect(attention.selectOnArrival(connection(6)), isFalse);
      expect(attention.selectOnArrival(pending), isTrue);
      expect(attention.selectOnArrival(remote), isTrue);
      expect(CmAttention().selectOnArrival(first), isTrue);
    });

    test('new, parallel and refreshed sessions share one taskbar entry', () {
      expect(attention.update([first]),
          (level: CmAttentionLevel.taskbar, clientId: 1));
      expect(attention.update([first, second]).level, none);
      expect(attention.update([second, first]).level, none);
      expect(attention.update([second]).level, none);
      expect(attention.update([connection(5)]).level, none);
      expect(attention.update([second, connection(5)]),
          (level: CmAttentionLevel.taskbar, clientId: 2));
    });

    test('disconnect clears the group and a reconnect can be shown', () {
      attention.update([first]);
      expect(
          attention.update([connection(1, kind: terminal, disconnected: true)])
              .level,
          none);
      expect(attention.update([first]).level, CmAttentionLevel.taskbar);
      expect(attention.update([]).level, none);
      expect(attention.update([second]).level, CmAttentionLevel.taskbar);
    });

    test('approval wins over a desktop, tunnel and terminal in either order',
        () {
      for (final snapshot in [
        [first, remote, pending, connection(6)],
        [pending, connection(6), remote, first],
      ]) {
        expect(attention.update(snapshot),
            (level: CmAttentionLevel.approval, clientId: pending.id));
        expect(attention.update(snapshot).level, none);
        attention.update([]);
      }
    });

    test('queued taskbar updates yield to live approvals and desktop tabs', () {
      expect(attention.update([first]).level, CmAttentionLevel.taskbar);
      expect(attention.taskbarTarget([first, pending]), isNull);
      expect(attention.taskbarTarget([pending, first]), isNull);
      expect(attention.taskbarTarget([remote, first]), isNull);
      expect(attention.taskbarTarget([first, remote]), isNull);
      expect(attention.taskbarTarget([connection(5), first]), first.id);
      final gone = connection(first.id, kind: terminal, disconnected: true);
      expect(attention.taskbarTarget([gone, second]), second.id);
      expect(attention.taskbarTarget([gone]), isNull);
      expect(attention.taskbarTarget([]), isNull);
      expect(CmAttention().taskbarTarget([first]), isNull);
    });

    test('an outstanding approval stays ahead of later authorized tabs', () {
      expect(attention.hasPendingApproval, isFalse);
      attention.update([pending]);
      expect(attention.hasPendingApproval, isTrue);
      for (final tab in [first, remote, connection(6)]) {
        expect(attention.selectOnArrival(tab), isFalse);
        expect(attention.update([pending, tab]), (level: none, clientId: null));
        expect(attention.hasPendingApproval, isTrue);
      }
      expect(attention.update([pending, remote]).level, none);
      attention.update([remote]);
      expect(attention.hasPendingApproval, isFalse);
      expect(attention.selectOnArrival(remote), isTrue);
    });

    test('only the last completed decision releases the approval window', () {
      final other = connection(5, authorized: false);
      final accepted = connection(pending.id, kind: terminal);
      final expired = connection(other.id, authorized: false, disconnected: true);
      attention.update([pending]);
      expect(attention.update([pending, other]),
          (level: CmAttentionLevel.approval, clientId: other.id));
      attention.update([accepted, other]);
      expect(attention.hasPendingApproval, isTrue);
      attention.update([accepted, expired]);
      expect(attention.hasPendingApproval, isFalse);
      attention.update([accepted, other]);
      expect(attention.hasPendingApproval, isTrue);
      attention.update([]);
      expect(attention.hasPendingApproval, isFalse);
    });

    test('accepting one request keeps other approvals actionable', () {
      final other = connection(5, authorized: false);
      final accepted = connection(pending.id, kind: terminal);
      final gone = connection(5, authorized: false, disconnected: true);
      expect(attention.pendingApproval([first, pending, other]), pending.id);
      attention.update([first, pending, other]);
      expect(attention.update([first, accepted, other]).level, none);
      expect(attention.pendingApproval([first, accepted, other]), other.id);
      expect(attention.pendingApproval([first, other]), other.id);
      expect(attention.pendingApproval([first, accepted, gone]), isNull);
      expect(attention.pendingApproval([first, connection(5)]), isNull);
      expect(attention.pendingApproval([]), isNull);
    });

    test('approval after authorization is never suppressed', () {
      attention.update([first]);
      final challenge = connection(1, kind: terminal, authorized: false);
      expect(attention.update([challenge, second]),
          (level: CmAttentionLevel.approval, clientId: 1));
      expect(attention.update([first, second]).level, none);
    });

    test('approving a terminal never reopens or minimizes its panel', () {
      expect(attention.update([pending]).level, CmAttentionLevel.approval);
      expect(attention.update([connection(3, kind: terminal)]).level, none);
    });

    test('desktop still gets attention, terminals cannot use tunnel close', () {
      expect(attention.update([first, remote]),
          (level: CmAttentionLevel.connection, clientId: remote.id));
      expect(attention.update([first, remote, second]).level, none);
      expect(hasOnlyAuthorizedCmTunnels([first, connection(6)]), isFalse);
      expect(hasOnlyAuthorizedCmTunnels([first]), isFalse);
    });

    test('without a taskbar the original terminal presentation is preserved',
        () {
      expect(CmAttention().update([first]).level, CmAttentionLevel.connection);
    });
  });

  test('dismissal can keep authorized TCP tunnels running', () {
    final gone =
        connection(3, kind: CmSessionKind.interactive, disconnected: true);
    expect(hasOnlyAuthorizedCmTunnels([connection(1), connection(2), gone]),
        isTrue);
    expect(hasOnlyAuthorizedCmTunnels([gone]), isFalse);
  });

  test('interactive connections and pending approvals use normal close', () {
    final tunnel = connection(1);
    expect(
        hasOnlyAuthorizedCmTunnels(
            [tunnel, connection(2, kind: CmSessionKind.interactive)]),
        isFalse);
    expect(
        hasOnlyAuthorizedCmTunnels([tunnel, connection(2, authorized: false)]),
        isFalse);
  });
}
