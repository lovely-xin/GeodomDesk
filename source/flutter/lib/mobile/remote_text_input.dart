import 'package:flutter/widgets.dart';

/// The hidden mobile editor includes placeholder characters so backspace
/// continues to work even before the first local character was entered.
class RemoteTextInput {
  RemoteTextInput(
    this.controller, {
    required this.allowed,
    required this.backspace,
    required this.insert,
  })  : _committed = controller.text,
        _padding = controller.text,
        _prefix = controller.text {
    controller.addListener(_changed);
  }

  final TextEditingController controller;
  final bool Function() allowed;
  final VoidCallback backspace;
  final ValueChanged<String> insert;
  final String _padding;
  String _committed;
  String _prefix;
  bool _interrupted = false;

  void reset() {
    _interrupted = false;
    _committed = _prefix = _padding;
    controller.text = _padding;
  }

  void dispose() => controller.removeListener(_changed);

  void _changed() {
    final value = controller.value;
    final next = value.text;
    final old = _committed;
    if (next == old) return;
    if (_interrupted || !allowed()) {
      // Never replay input received while control was disabled.
      _interrupted = true;
      return;
    }
    // onChanged(String) misses a commit that only clears the composing range.
    if (value.isComposingRangeValid && !value.composing.isCollapsed) return;
    _committed = next;

    // Some keyboards replace the entire field when pasting. Never turn the
    // invisible padding into a large deletion on the remote computer.
    if (!next.startsWith(_prefix)) {
      if (_prefix.startsWith(next)) {
        for (final _ in old.substring(_prefix.length).characters) {
          backspace();
        }
        // Deleting the entire placeholder must not send 1024 backspaces.
        if (old == _prefix || next.isNotEmpty) backspace();
        _prefix = next;
      } else {
        _prefix = '';
        if (next.isNotEmpty) insert(next);
      }
      return;
    }
    final previous = old.substring(_prefix.length);
    final current = next.substring(_prefix.length);
    // The remote caret follows the committed suffix, even when the IME is
    // editing inside paired punctuation. Remove whole grapheme clusters.
    final before = previous.characters.iterator;
    final after = current.characters.iterator;
    int offset = 0;
    while (before.moveNext()) {
      if (!after.moveNext() || before.current != after.current) {
        do {
          backspace();
        } while (before.moveNext());
        break;
      }
      offset += after.current.length;
    }
    if (offset < current.length) insert(current.substring(offset));
  }
}
