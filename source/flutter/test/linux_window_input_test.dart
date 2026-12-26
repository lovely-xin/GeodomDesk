import 'dart:async';

import 'package:flutter_hbb/desktop/pages/linux_window_input.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('tabs share focus and a detached engine starts unfocused', () async {
    int starts = 0;
    int stops = 0;
    final events = StreamController<bool>.broadcast(
        sync: true, onListen: () => starts++, onCancel: () => stops++);
    final focus = LinuxWindowInput(events.stream);
    final first = <bool>[];
    final second = <bool>[];
    void a() => first.add(focus.value);
    void b() => second.add(focus.value);
    focus.addListener(a);
    expect(focus.value, isFalse);
    events.add(true);
    focus.addListener(b);
    expect(focus.value, isTrue);
    expect(starts, 1);
    events.add(true);
    focus.removeListener(a);
    expect(stops, 0);
    events.add(false);
    events.add(true);
    focus.removeListener(b);
    expect(stops, 1);
    expect(first, [true]);
    expect(second, [false, true]);
    expect(focus.value, isFalse);
    focus.addListener(b);
    expect(starts, 2);
    events.add(true);
    events.addError(StateError('channel closed'));
    expect(focus.value, isFalse);
    expect(second, [false, true, true, false]);
    focus.dispose();
    expect(stops, 2);
    await events.close();
  });
}
