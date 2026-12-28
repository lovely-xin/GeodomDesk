import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../common.dart';
import '../models/model.dart' show FFI;

class AndroidDocuments {
  static const root = '/@rustdesk/';

  static bool isPath(String path) => path.startsWith(root);

  static bool isRoot(String path) =>
      RegExp(r'^/@rustdesk/tree/[^/]+/[^/]+$').hasMatch(path);

  static String displayPath(String path) {
    if (!isPath(path)) return path;
    return path.replaceFirst(RegExp(r'^/@rustdesk/tree/[^/]+/'), '');
  }

  static Future<Map<String, dynamic>?> selectFolder(
      {bool share = false, FFI? owner}) async {
    final ffi = owner ?? gFFI;
    // Android can finish a picker after the same FFI has started a new session.
    final epoch = ffi.sessionEpoch;
    // Settings also opens pickers before the first connection. There is then
    // no transport to suspend and no old session for start() to clear.
    final tracking = epoch != 0 && !ffi.closed;
    if (tracking) ffi.ffiModel.beginAndroidDocumentPicker();
    try {
      final result = await ffi.invokeMethodWithResult<String>(
          'document_folder', {'share': share});
      if (epoch != ffi.sessionEpoch) return null;
      return result == null ? null : jsonDecode(result) as Map<String, dynamic>;
    } catch (_) {
      if (epoch != ffi.sessionEpoch) return null;
      rethrow;
    } finally {
      if (tracking && epoch == ffi.sessionEpoch) {
        ffi.ffiModel.endAndroidDocumentPicker();
      }
    }
  }

  static Future<String> workspace({bool share = false}) async {
    final path = await gFFI
        .invokeMethodWithResult<String>('document_workspace', {'share': share});
    if (path == null || path.isEmpty) {
      throw StateError('App workspace is unavailable');
    }
    return path;
  }

  static Future<bool> requireLogFolder({FFI? owner}) async {
    final ffi = owner ?? gFFI;
    final epoch = ffi.sessionEpoch;
    final tracking = epoch != 0 && !ffi.closed;
    if (tracking) ffi.ffiModel.beginAndroidDocumentPicker();
    try {
      final ready = await ffi.invokeMethodWithResult<bool>(
          'document_require_log_folder', {'checkOnly': true});
      if (epoch != ffi.sessionEpoch) return false;
      if (ready == null) {
        throw StateError('Log directory setup did not complete');
      }
      if (ready) return true;
      if (!await _confirmLogFolder(ffi) || epoch != ffi.sessionEpoch) {
        return false;
      }
      final selected = await ffi
          .invokeMethodWithResult<bool>('document_require_log_folder');
      if (epoch != ffi.sessionEpoch) return false;
      if (selected == null) {
        throw StateError('Log directory setup did not complete');
      }
      return selected;
    } catch (error) {
      if (epoch != ffi.sessionEpoch) return false;
      debugPrint('Log directory setup failed');
      await ffi.dialogManager.show<void>(
        (_, close, __) => CustomAlertDialog(
          title: Text(translate('Error')),
          content: Text(error is PlatformException
              ? translate(error.message ?? 'Failed')
              : error.toString()),
          actions: [
            TextButton(onPressed: close, child: Text(translate('OK'))),
          ],
          onSubmit: close,
          onCancel: close,
        ),
        backDismiss: true,
        forceGlobal: true,
      );
      rethrow;
    } finally {
      if (tracking && epoch == ffi.sessionEpoch) {
        ffi.ffiModel.endAndroidDocumentPicker();
      }
    }
  }

  static Future<bool> _confirmLogFolder(FFI ffi) async =>
      await ffi.dialogManager.show<bool>(
        (_, close, __) => CustomAlertDialog(
          title: Text(translate('Permissions')),
          content: Text(
              '${translate('android-logs-folder-tip')}\n'),
          actions: [
            TextButton(
              onPressed: () => close(true),
              child: Text(translate('Choose folder')),
            ),
          ],
          onCancel: () => close(false),
        ),
        backDismiss: true,
        forceGlobal: true,
      ) ==
      true;
}
