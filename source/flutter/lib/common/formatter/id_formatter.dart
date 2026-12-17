import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

class IDTextEditingController extends TextEditingController {
  IDTextEditingController({String? text}) : super(text: text);

  String get id => trimID(value.text);

  set id(String newID) => text = formatID(newID);
}

class IDTextInputFormatter extends TextInputFormatter {
  @override
  TextEditingValue formatEditUpdate(
      TextEditingValue oldValue, TextEditingValue newValue) {
    if (!newValue.composing.isCollapsed ||
        (newValue.text == oldValue.text && oldValue.composing.isCollapsed)) {
      return newValue;
    }
    final formatted = formatID(newValue.text);
    if (formatted == newValue.text) return newValue;
    // Backspace can delete just a grouping space. Keep the digits intact
    // and move past the separator, otherwise every press repeats that edit.
    final caret = newValue.selection.extentOffset;
    if (formatted == oldValue.text &&
        oldValue.selection.isCollapsed &&
        newValue.selection.isCollapsed &&
        caret >= 0 &&
        oldValue.selection.extentOffset == caret + 1 &&
        oldValue.text.length == newValue.text.length + 1 &&
        caret < formatted.length &&
        formatted[caret] == ' ') {
      return newValue.copyWith(text: formatted);
    }

    // Grouping inserts spaces and pastes can remove many more. Anchor each
    // selection end to the remaining digits, including the relay suffix.
    int offset(int position) {
      if (position < 0) return -1;
      if (position >= newValue.text.length) return formatted.length;
      final remaining = trimID(newValue.text.substring(position)).length;
      if (remaining == 0) return formatted.length;
      var i = formatted.length;
      var count = 0;
      while (i > 0 && count < remaining) {
        if (formatted[--i] != ' ') count++;
      }
      return i;
    }

    return TextEditingValue(
      text: formatted,
      selection: newValue.selection.copyWith(
        baseOffset: offset(newValue.selection.baseOffset),
        extentOffset: offset(newValue.selection.extentOffset),
      ),
    );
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

String formatID(String id) {
  String id2 = id.replaceAll(_whitespace, '');
  String suffix = '';
  if (id2.endsWith(r'\r') || id2.endsWith(r'/r')) {
    suffix = id2.substring(id2.length - 2, id2.length);
    id2 = id2.substring(0, id2.length - 2);
  }
  if (!_digits.hasMatch(id2)) return id;
  if (id2.length <= 3) return id2 + suffix;
  final first = (id2.length - 1) % 3 + 1;
  final grouped = StringBuffer(id2.substring(0, first));
  for (var i = first; i < id2.length; i += 3) {
    grouped
      ..write(' ')
      ..write(id2.substring(i, i + 3));
  }
  return (grouped..write(suffix)).toString();
}

String trimID(String id) {
  return id.replaceAll(_whitespace, '');
}
