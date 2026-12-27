import 'package:flutter/material.dart';

class IDTextEditingController extends TextEditingController {
  IDTextEditingController({String? text}) : super(text: text);

  String get id => trimID(value.text);

  set id(String newID) => text = idForEditing(newID);

  // Updating the platform's editing state after every digit can overwrite
  // keystrokes already queued by the IME. Group the painted digits only.
  @override
  TextSpan buildTextSpan({
    required BuildContext context,
    TextStyle? style,
    required bool withComposing,
  }) {
    final input = text;
    // Keep composition, hostnames and arbitrary pasted text on the normal
    // path. Bound the number of spans without limiting the editable value.
    final end = input.length <= 32 ? _digitCount(input) : 0;
    if (end <= 3 || !value.composing.isCollapsed) {
      return super.buildTextSpan(
          context: context, style: style, withComposing: withComposing);
    }
    final separator = TextStyle(
        letterSpacing:
            (style?.letterSpacing ?? 0.0) + (style?.fontSize ?? 14.0) * .26);
    final spans = <TextSpan>[];
    var start = 0;
    for (var i = _firstGroup(end); i < end; i += 3) {
      if (i - 1 > start) {
        spans.add(TextSpan(text: input.substring(start, i - 1)));
      }
      spans.add(TextSpan(text: input[i - 1], style: separator));
      start = i;
    }
    spans.add(TextSpan(text: input.substring(start)));
    return TextSpan(style: style, children: spans);
  }
}

// Pasted IDs can carry a trailing newline or tab (e.g. copied from a
// spreadsheet cell) or non-breaking spaces, so strip all whitespace, not only
// plain spaces.
final _whitespace = RegExp(r'\s');
final _digits = RegExp(r'^\d+$');

String peerSearchQuery(String text) {
  final trimmed = text.trim();
  final digits = trimID(trimmed);
  return _digits.hasMatch(digits) ? digits : trimmed.toLowerCase();
}

int _digitCount(String id) {
  final end =
      id.endsWith(r'\r') || id.endsWith('/r') ? id.length - 2 : id.length;
  return _digits.hasMatch(id.substring(0, end)) ? end : 0;
}

int _firstGroup(int count) => (count - 1) % 3 + 1;

String idForEditing(String id) {
  final compact = trimID(id);
  return _digitCount(compact) == 0 ? id : compact;
}

String formatID(String id) {
  final compact = trimID(id);
  final end = _digitCount(compact);
  if (end == 0) return id;
  if (end <= 3) return compact;
  final first = _firstGroup(end);
  final grouped = StringBuffer(compact.substring(0, first));
  for (var i = first; i < end; i += 3) {
    grouped
      ..write(' ')
      ..write(compact.substring(i, i + 3));
  }
  return (grouped..write(compact.substring(end))).toString();
}

String trimID(String id) => id.replaceAll(_whitespace, '');
