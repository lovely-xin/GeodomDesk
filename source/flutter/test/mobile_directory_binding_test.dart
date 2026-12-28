import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_breadcrumb/flutter_breadcrumb.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/mobile/pages/file_manager_page.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart' show FFI, FfiModel;
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_hbb/utils/android_documents.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:get/get.dart';

import 'fixtures/client_binding.dart';

class _Picker extends Fake implements FfiModel {
  int active = 0;
  @override
  void beginAndroidDocumentPicker() => active++;
  @override
  void endAndroidDocumentPicker() => active--;
}

class _Local extends Fake implements FileController {
  @override
  final directory = (FileDirectory()..path = 'test').obs;
  @override
  final options = DirectoryOptions().obs;
  int refreshes = 0;

  @override
  Future<bool> refresh({bool reportErrors = false}) async {
    refreshes++;
    return true;
  }
}

class _Files extends Fake implements FileModel {
  @override
  final _Local localController = _Local();
  final confirming = Completer<void>();
  final confirm = Completer<bool>();

  @override
  Future<({bool overwrite, bool remember})?> showFileConfirmDialog(
      String title, String content, bool showCheckbox, bool isIdentical) async {
    confirming.complete();
    return (overwrite: await confirm.future, remember: false);
  }
}

class _Parent extends Fake implements FFI {
  @override
  int sessionEpoch = 1;
  @override
  bool closed = false;
  @override
  final _Picker ffiModel = _Picker();
  @override
  final _Files fileModel = _Files();

  final picked = Completer<Object>();
  final copying = Completer<void>();
  final copied = Completer<bool>();
  final imports = <String>[];

  @override
  Future<T?> invokeMethodWithResult<T>(String method, [dynamic arguments]) async =>
      (await picked.future) as T?;

  @override
  Future<bool> invokeMethod(String method, [dynamic arguments]) {
    imports.add(method);
    if (!copying.isCompleted) copying.complete();
    return copied.future;
  }
}

void main() {
  setUp(() => platformFFI.setBindingForTesting(ClientBinding()));

  test('settings cannot leave the first connection in picker mode', () async {
    final ffi = _Parent()..sessionEpoch = 0;
    final picked = AndroidDocuments.selectFolder(owner: ffi, share: true);
    expect(ffi.ffiModel.active, 0);
    ffi.sessionEpoch++;
    ffi.picked.complete('{"path":"selected"}');
    expect(await picked, isNull);
    expect(ffi.ffiModel.active, 0);
  });

  test('settings can still check the log folder after a session closed',
      () async {
    final ffi = _Parent()..closed = true;
    final checked = AndroidDocuments.requireLogFolder(owner: ffi);
    expect(ffi.ffiModel.active, 0);
    ffi.picked.complete(true);
    expect(await checked, isTrue);
    expect(ffi.ffiModel.active, 0);
  });

  for (final replaced in [false, true]) {
    test('folder selection stays with its session (replaced=$replaced)', () async {
      final ffi = _Parent();
      final picked = AndroidDocuments.selectFolder(owner: ffi);
      expect(ffi.ffiModel.active, 1);
      if (replaced) ffi.sessionEpoch++;
      ffi.picked.complete('{"path":"selected"}');
      expect(await picked, replaced ? isNull : equals({'path': 'selected'}));
      expect(ffi.ffiModel.active, replaced ? 1 : 0);
    });

    test('log directory check stays with its session (replaced=$replaced)',
        () async {
      final ffi = _Parent();
      final checked = AndroidDocuments.requireLogFolder(owner: ffi);
      expect(ffi.ffiModel.active, 1);
      if (replaced) ffi.sessionEpoch++;
      ffi.picked.complete(!replaced);
      expect(await checked, !replaced);
      expect(ffi.ffiModel.active, replaced ? 1 : 0);
    });
  }

  for (final folder in [false, true]) {
    final selection = {
      'uri': 'content://fixture/selected',
      'name': folder ? 'fixtures' : 'mobile_directory_binding_test.dart',
    };
    test('an old picker cannot end a new picker (folder=$folder)', () async {
      final ffi = _Parent();
      final actions = MobileFileActions(ffi, () => true);
      final result = folder ? actions.importFolder() : actions.importFiles();
      expect(ffi.ffiModel.active, 1);
      ffi.sessionEpoch++;
      // The replacement session has reset the picker state and opened its own.
      ffi.ffiModel.active = 1;
      ffi.picked.complete(folder ? selection : [selection]);
      await result;
      expect(ffi.ffiModel.active, 1);
      expect(ffi.fileModel.confirming.isCompleted, isFalse);
      expect(ffi.imports, isEmpty);
      expect(ffi.fileModel.localController.refreshes, 0);
    });

    test('stale overwrite confirmation cannot start a copy (folder=$folder)',
        () async {
      final ffi = _Parent();
      final actions = MobileFileActions(ffi, () => true);
      final result = folder ? actions.importFolder() : actions.importFiles();
      // Both paths exist in the test package. The fake never writes them.
      ffi.picked.complete(folder ? selection : [selection]);
      await ffi.fileModel.confirming.future.timeout(const Duration(seconds: 3));
      expect(ffi.ffiModel.active, 0);
      ffi.sessionEpoch++;
      ffi.fileModel.confirm.complete(true);
      await result;
      expect(ffi.imports, isEmpty);
      expect(ffi.fileModel.localController.refreshes, 0);
    });
  }

  for (final state in ['active', 'closed', 'replaced', 'unmounted']) {
    test('a multi-file import resumes only in its original session ($state)',
        () async {
      final ffi = _Parent();
      var mounted = true;
      final actions = MobileFileActions(ffi, () => mounted);
      final result = actions.importFiles();
      ffi.picked.complete([
        for (final name in ['first', 'second'])
          {'uri': 'content://fixture/$name', 'name': '$name.fixture'},
      ]);
      await ffi.copying.future.timeout(const Duration(seconds: 3));
      if (state == 'replaced') ffi.sessionEpoch++;
      if (state == 'closed') ffi.closed = true;
      if (state == 'unmounted') mounted = false;
      ffi.copied.complete(true);
      await result;
      expect(ffi.imports, [
        AndroidChannel.kImportFile,
        if (state == 'active') AndroidChannel.kImportFile,
      ]);
      expect(ffi.fileModel.localController.refreshes, state == 'active' ? 1 : 0);
    });
  }

  testWidgets('breadcrumbs follow only the visible directory', (tester) async {
    final model = FileModel(WeakReference(_Parent()));
    final local = model.localController;
    final remote = model.remoteController;
    final selection = SelectMode.local.obs;
    final item = Entry()..name = 'selected';
    local.selectedItems.add(item);
    FileDirectory path(String end) =>
        FileDirectory()..path = '/${'dir/' * 13}$end';
    Future<void> show(FileController side) async {
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(
          body: FileManagerView(controller: side, selectMode: selection),
        ),
      ));
      await tester.pumpAndSettle();
    }

    ScrollPosition position() => tester
        .state<ScrollableState>(find.descendant(
          of: find.byType(BreadCrumb),
          matching: find.byType(Scrollable),
        ))
        .position;

    local.directory.value = path('local');
    remote.directory.value = path('remote');
    await show(local);
    expect(position().maxScrollExtent, greaterThan(0));
    final initial = position().extentAfter;
    position().jumpTo(0);
    await show(remote);
    final switched = position().extentAfter;
    position().jumpTo(0);
    local.directory.value = path('hidden');
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 250));
    await tester.pumpAndSettle();
    final hidden = position().pixels;
    position().jumpTo(0);
    remote.directory.value = path('child');
    await tester.pumpAndSettle();
    final navigated = position().extentAfter;
    expect(local.selectedItems.items.single, same(item));
    expect(remote.selectedItems.items, isEmpty);
    await tester.pumpWidget(const SizedBox.shrink());
    local.directory.value = path('closed');
    remote.directory.value = path('closed');
    await tester.pump();
    expect((initial, switched, hidden, navigated), (0, 0, 0, 0));
  });
}
