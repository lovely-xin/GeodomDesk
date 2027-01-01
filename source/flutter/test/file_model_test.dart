import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart' show MaterialApp, Scaffold, Text;
import 'package:flutter_hbb/common.dart'
    show MyTheme, OverlayDialogManager, globalKey;
import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-0000-0000-000000000000');

class _FakeFFI implements FFI {
  @override
  String id = 'test-peer';
  @override
  UuidValue get sessionId => _sessionId;
  @override
  late final FfiModel ffiModel = FfiModel(WeakReference(this));
  @override
  final dialogManager = OverlayDialogManager();

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

FileController _createController(FileFetcher fileFetcher) {
  final ffi = _FakeFFI();
  return FileController(
    isLocal: false,
    getSessionID: () => _sessionId,
    rootState: WeakReference(ffi),
    jobController: JobController(() => _sessionId, () => null),
    fileFetcher: fileFetcher,
    getOtherSideDirectoryData: () =>
        DirectoryData(FileDirectory(), DirectoryOptions()),
  );
}

FileDirectory _directory(String path) => FileDirectory()..path = path;

String _directoryJson(String path) => jsonEncode({
      'id': 0,
      'path': path,
      'entries': <Object>[],
    });

class _SentRead {
  final String path;
  final bool includeHidden;

  const _SentRead(this.path, this.includeHidden);
}

class _FileBinding extends Fake implements RustdeskImpl {
  int _jobId = 0;
  final emptyDirsDispatch = Completer<void>();
  final added = <int>[];
  final resumed = <int>[];

  @override
  Future<void> sessionAddJob({
    required UuidValue sessionId,
    required int actId,
    required String path,
    required String to,
    required int fileNum,
    required bool includeHidden,
    required bool isRemote,
    dynamic hint,
  }) async =>
      added.add(actId);

  @override
  Future<void> sessionResumeJob({
    required UuidValue sessionId,
    required int actId,
    required bool isRemote,
    dynamic hint,
  }) async =>
      resumed.add(actId);

  @override
  Future<void> sessionReadRemoteEmptyDirsRecursiveSync(
          {required UuidValue sessionId,
          required String path,
          required bool includeHidden,
          dynamic hint}) =>
      emptyDirsDispatch.future;

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      '${++_jobId}';
}

class _ConflictBinding extends _FileBinding {
  final answers = <(int, int, bool, bool)>[];
  final cancelled = <int>[];

  @override
  Future<void> sessionSetConfirmOverrideFile({
    required UuidValue sessionId,
    required int actId,
    required int fileNum,
    required bool needOverride,
    required bool remember,
    required bool isUpload,
    dynamic hint,
  }) async {
    answers.add((actId, fileNum, needOverride, remember));
  }

  @override
  Future<void> sessionCancelJob({
    required UuidValue sessionId,
    required int actId,
    dynamic hint,
  }) async =>
      cancelled.add(actId);
}

class _Conflicts extends FileModel {
  final prompts = <Completer<({bool overwrite, bool remember})?>>[];

  _Conflicts(FFI owner) : super(WeakReference(owner));

  @override
  Future<({bool overwrite, bool remember})?> showFileConfirmDialog(
      String title, String content, bool showCheckbox, bool isIdentical) {
    final wait = Completer<({bool overwrite, bool remember})?>();
    prompts.add(wait);
    return wait.future;
  }

  Future<void> conflict(int id, [int index = 0]) =>
      postOverrideFileConfirm({'id': '$id', 'file_num': '$index'});
}

class _DirectoryBinding extends _FileBinding {
  late void Function(int) listTree;
  int? directoryRequest;

  @override
  Future<void> sessionReadDirToRemoveRecursive(
      {required UuidValue sessionId,
      required int actId,
      required String path,
      required bool isRemote,
      required bool showHidden,
      dynamic hint}) async {
    listTree(actId);
  }

  @override
  Future<void> sessionRemoveAllEmptyDirs(
      {required UuidValue sessionId,
      required int actId,
      required String path,
      required bool isRemote,
      dynamic hint}) async {
    directoryRequest = actId;
  }

  @override
  Future<String> sessionGetPeerOption(
          {required UuidValue sessionId,
          required String name,
          dynamic hint}) async =>
      name == 'remote_dir' ? '/home/documents' : '';
}

class _ReconnectBinding extends _DirectoryBinding {
  final reads = <String>[];
  final saved = <String, String>{};

  @override
  Future<void> sessionReadRemoteDir({
    required UuidValue sessionId,
    required String path,
    required bool includeHidden,
    dynamic hint,
  }) async {
    reads.add(path);
  }

  @override
  Future<void> sessionPeerOption({
    required UuidValue sessionId,
    required String name,
    required String value,
    dynamic hint,
  }) async {
    saved[name] = value;
  }
}

class _NavigationBinding extends _DirectoryBinding {
  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      '[$name]';
}

Future<void> _showFileManagerOverlay(WidgetTester tester) async {
  platformFFI.setBindingForTesting(_NavigationBinding());
  await tester.pumpWidget(MaterialApp(
    navigatorKey: globalKey,
    theme: MyTheme.lightTheme,
    home: const Scaffold(),
  ));
}

class _DeletingController extends FileController {
  @override
  OverlayDialogManager? get dialogManager => null;

  final confirmations = <String>[];
  bool holdReply = false;

  _DeletingController()
      : super(
          isLocal: false,
          getSessionID: () => _sessionId,
          rootState: WeakReference(_FakeFFI()),
          jobController: JobController(() => _sessionId, () => null),
          fileFetcher: FileFetcher(() => _sessionId),
          getOtherSideDirectoryData: () =>
              DirectoryData(FileDirectory(), DirectoryOptions()),
        );

  @override
  Future<bool?> showRemoveDialog(
      String title, String content, bool showCheckbox) async {
    confirmations.add(content);
    return true;
  }

  @override
  Future<void> sendRemoveFile(String path, int fileNum, int actId) async {
    if (holdReply) return;
    scheduleMicrotask(() {
      selectedItems.reconcile(
          selectedItems.items.where((entry) => entry.path != path).toList());
      unawaited(
          jobController.jobDone({'id': '$actId', 'file_num': '$fileNum'}));
    });
  }

  @override
  Future<bool> refresh({bool reportErrors = false}) async => true;
}

void main() {
  final folderError = find
      .text('[Could not open the folder. Check permissions and try again.]');

  for (final scenario in ['completion', 'reconnect', 'dispatch reconnect']) {
    testWidgets('SAF retry after $scenario', (tester) async {
      const path = '/@rustdesk/tree/grant/root';
      final response = jsonEncode({
        'path': path,
        'empty_dirs': [jsonDecode(_directoryJson('$path/empty'))],
      });
      final binding = _FileBinding();
      platformFFI.setBindingForTesting(binding);
      final fetcher = FileFetcher(() => _sessionId);
      final first = expectLater(
          fetcher.readEmptyDirs(path, false, false),
          scenario == 'completion'
              ? completion(isNotEmpty)
              : throwsA(isA<StateError>()));
      try {
        if (scenario != 'dispatch reconnect')
          binding.emptyDirsDispatch.complete();
        await tester.pump(const Duration(seconds: 3));
        if (scenario != 'completion') {
          fetcher.beginRemoteSession();
        } else {
          fetcher.tryCompleteEmptyDirsTask(response, 'false');
        }
        if (scenario == 'dispatch reconnect')
          binding.emptyDirsDispatch.complete();
        await tester.pump();
        final retry = expectLater(
            fetcher.readEmptyDirs(path, false, false).then((directories) =>
                directories.map((directory) => directory.path)),
            completion(['$path/empty']));
        await tester.pump();
        await tester.pump(const Duration(seconds: 28));
        fetcher.tryCompleteEmptyDirsTask(response, 'false');
        await tester.pump(const Duration(seconds: 2));
        await retry;
      } finally {
        await tester.pump(const Duration(seconds: 30));
      }
      await first;
    });
  }

  test('removal waits for its own file even when another job completes',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final jobs = JobController(() => _sessionId, () => null);
    final removal = jobs.addDeleteDirJob(Entry()..path = '/dir', true, 4);
    final send = jobs.addTransferJob(Entry()..path = '/upload', false).id;
    final result = jobs.removeEntry(removal, 2, () async {});
    await jobs.jobDone({'id': '$send', 'file_num': '2'});
    await jobs.jobDone({'id': '$removal', 'file_num': '1'});
    jobs.jobError({'id': '$removal', 'file_num': '2', 'err': 'Denied'});
    expect(await result, isFalse);
    expect(jobs.jobTable.first.state, JobState.error);
    expect(jobs.jobTable.last.state, JobState.done);
  });

  for (final denied in [false, true]) {
    test('dismissed folder deletion ignores a late reply (denied $denied)',
        () async {
      platformFFI.setBindingForTesting(_FileBinding());
      final jobs = JobController(() => _sessionId, () => null);
      int start() => jobs.addDeleteDirJob(Entry()..path = '/dir', true, 2);
      final old = start();
      final pending = jobs.removeEntry(old, 0, () async {});
      jobs.dismissJob(jobs.jobTable.single);

      final retry = start();
      final active = jobs.removeEntry(retry, 0, () async {});
      final reply = {'id': '$old', 'file_num': '0'};
      if (denied) {
        jobs.jobError({...reply, 'err': 'Denied'});
      } else {
        await jobs.jobDone(reply);
      }
      await jobs.jobDone({'id': '$retry', 'file_num': '0'});
      expect(await pending, isFalse);
      expect(await active, isTrue);
      expect(jobs.jobTable.single.err, isEmpty);

      // A stale confirmation cannot dispatch another file or its parent.
      final sent = <int>[];
      Future<void> send(int id, int index) async {
        sent.add(id);
        await jobs.jobDone({'id': '$id', 'file_num': '$index'});
      }

      final parent = JobController.jobID.next();
      await jobs.removeEntry(old, 1, () => send(old, 1));
      await jobs.removeEntry(parent, 0, () => send(parent, 0), directoryJob: old);
      expect(sent, isEmpty);
    });
  }

  void progress(JobController jobs, JobProgress job, int fileNum, int bytes) {
    jobs.tryUpdateJobProgress({
      'id': '${job.id}',
      'file_num': '$fileNum',
      'finished_size': '$bytes',
      'speed': '0',
    });
  }

  test('only a sent upload batch waits for the receiver', () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final jobs = JobController(() => _sessionId, () => null);
    final upload = jobs.addTransferJob(Entry()..path = '/folder', false)
      ..fileCount = 2
      ..totalSize = 1000;
    final download = jobs.addTransferJob(Entry()..path = '/download', true)
      ..fileCount = 1;
    progress(jobs, upload, 0, 999);
    expect(upload.percentText, '99%');
    expect(upload.waitingForReceiver, isFalse);
    progress(jobs, download, 1, 0);
    expect(download.waitingForReceiver, isFalse);

    final folder = jobs.addTransferJob(Entry()..path = '/empty-dir', false);
    expect(folder.waitingForReceiver, isFalse);
    progress(jobs, folder, -1, 0);
    expect(folder.waitingForReceiver, isFalse);
    progress(jobs, folder, 0, 0);
    expect(folder.waitingForReceiver, isTrue);
    expect(folder.getStatus(), isEmpty);

    // Skipping the last file can leave the sent size below the batch size.
    progress(jobs, upload, 2, 999);
    expect(upload.waitingForReceiver, isTrue);
    expect(upload.display(), 'Waiting for receiver confirmation');
    expect(upload.finishedSize, 999);
    final directories = Completer<bool>();
    upload.pendingDirectories = directories.future;
    final done = jobs.jobDone({'id': '${upload.id}', 'file_num': '2'});
    expect(upload.state, JobState.inProgress);
    directories.complete(true);
    await done;
    expect(upload.state, JobState.done);
    expect(upload.waitingForReceiver, isFalse);
  });

  test('document read errors and cancellation override upload progress',
      () async {
    final binding = _ConflictBinding();
    platformFFI.setBindingForTesting(binding);
    final jobs = JobController(() => _sessionId, () => null);
    final document = Entry()..path = '/@rustdesk/tree/a';
    final failed = jobs.addTransferJob(document, false)..fileCount = 1;
    jobs.jobError({
      'id': '${failed.id}',
      'file_num': '0',
      'err': 'Provider read failed',
    });
    progress(jobs, failed, 1, 0);
    expect(failed.waitingForReceiver, isFalse);
    expect(failed.state, JobState.error);
    expect(failed.err, 'Provider read failed');
    expect(failed.needsTransferRestart, isFalse);

    final empty = jobs.addTransferJob(Entry()..path = '/empty', false)
      ..fileCount = 1;
    progress(jobs, empty, 1, 0);
    expect(empty.waitingForReceiver, isTrue);
    expect(empty.getStatus(), endsWith('0.00 B'));
    jobs.dismissJob(empty);
    await jobs.jobDone({'id': '${empty.id}', 'file_num': '1'});
    expect(binding.cancelled, [empty.id]);
    expect(jobs.jobTable.single, failed);
  });

  test('changed upload and download lists keep the restart instruction',
      () async {
    final binding = _NavigationBinding();
    platformFFI.setBindingForTesting(binding);
    final jobs = JobController(() => _sessionId, () => null);
    const reason = 'Transfer file list changed. Restart the transfer.';
    for (final download in [false, true]) {
      final job = jobs.addTransferJob(Entry()..path = '/folder', download);
      if (!download) job.state = JobState.paused;
      final event = {'id': '${job.id}', 'file_num': '-1'};
      jobs.jobError({...event, 'err': reason});
      expect(await jobs.jobDone(event), isFalse);
      progress(jobs, job, 2, 512);
      jobs.jobError({...event, 'err': 'skipped'});
      await jobs.resumeJob(job.id);
      expect(job.state, JobState.error);
      expect(job.err, reason);
      expect(job.getStatus(), '[$reason]');
      expect(job.errorText, '[$reason]');
    }
    expect(binding.resumed, isEmpty);
  });

  test('source changes require a new upload or download', () async {
    final binding = _NavigationBinding();
    platformFFI.setBindingForTesting(binding);
    final jobs = JobController(() => _sessionId, () => null);
    const reason = 'Transfer source changed. Restart the transfer.';
    for (final download in [false, true]) {
      final job = jobs.addTransferJob(Entry()..path = '/file', download)
        ..fileCount = 1
        ..totalSize = 8;
      final event = {'id': '${job.id}', 'file_num': '0'};
      jobs.jobError({...event, 'err': reason});
      expect(job.getStatus(), '[$reason]');
      expect(job.errorText, '[$reason]');
      expect(await jobs.jobDone(event), isFalse);
      progress(jobs, job, 0, 8);
      jobs.jobError({...event, 'err': 'skipped'});
      await jobs.resumeJob(job.id);
      expect(job.state, JobState.error);
      expect(job.finishedSize, 0);
      expect(job.err, reason);
    }
    expect(binding.resumed, isEmpty);
  });

  test('an uncertain upload pauses on reconnect without duplicating a row',
      () async {
    final binding = _FileBinding();
    platformFFI.setBindingForTesting(binding);
    final jobs = JobController(() => _sessionId, () => null);
    final id = jobs.addTransferJob(Entry()..path = '/upload', false).id;
    final running = jobs.addTransferJob(Entry()..path = '/next', false).id;
    Future<void> restore(int key, String path, bool start) => jobs.loadLastJob({
          'value': jsonEncode({
            'id': key,
            'remote': '/dest',
            'to': path,
            'file_num': 0,
            'is_remote': false,
            'show_hidden': false,
            'auto_start': start,
          }),
        });
    final upload = jobs.jobTable.first..fileCount = 1;
    progress(jobs, upload, 1, 512);
    expect(upload.waitingForReceiver, isTrue);
    await restore(id, '/upload', false);
    await restore(running, '/next', true);
    expect(jobs.jobTable.length, 2);
    expect(jobs.jobTable.first.state, JobState.paused);
    expect(binding.added, [id, running]);
    expect(binding.resumed, [running]);
    await jobs.jobDone({'id': '$id', 'file_num': '1'});
    expect(jobs.jobTable.first.state, JobState.paused);
    await jobs.resumeJob(id);
    await jobs.resumeJob(id);
    expect(binding.resumed, [running, id]);
    expect(upload.waitingForReceiver, isFalse);
    expect(upload.finishedSize, 0);
    progress(jobs, upload, -1, 128);
    expect(upload.finishedSize, 128);
    jobs.jobError({'id': '$id', 'file_num': '0', 'err': 'Denied'});
    await jobs.jobDone({'id': '$id', 'file_num': '1'});
    expect(jobs.jobTable.first.state, JobState.error);
    jobs.dismissJob(jobs.jobTable.first);
    expect(jobs.jobTable.single.id, running);
  });

  test('closing a deletion stops the rest of the selected items', () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = _DeletingController()..holdReply = true;
    final jobs = controller.jobController;
    final items = controller.selectedItems;
    items.selectAll([Entry()..path = '/first', Entry()..path = '/next']);
    final removal = controller.removeAction(items);
    await Future<void>.delayed(Duration.zero);
    final active = jobs.jobTable.single;
    jobs.dismissJob(active);
    controller.holdReply = false;
    await jobs.jobDone({'id': '${active.id}', 'file_num': '0'});
    await removal;
    expect(controller.confirmations, ['/first']);
    expect(jobs.jobTable, isEmpty);
  });

  test('deletion confirms all five files despite refreshed selection',
      () async {
    platformFFI.setBindingForTesting(_FileBinding());
    final controller = _DeletingController();
    final files = ['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt']
        .map((name) => Entry()
          ..name = name
          ..path = '/selected/$name')
        .toList();
    controller.selectedItems.selectAll(files);

    await controller.removeAction(controller.selectedItems);

    expect(controller.confirmations, files.map((file) => file.path));
    expect(controller.selectedItems.items, isEmpty);
  });

  test('breadcrumbs shorten only paths inside the current home', () {
    final pane = _createController(FileFetcher(() => _sessionId));
    pane.homePath = '/home/user';
    pane.directory.value = _directory('/home/user/doc');
    expect(pane.shortPath, 'doc');
    pane.directory.value = _directory('/home/user2/doc');
    expect(pane.shortPath, '/home/user2/doc');
    pane.directory.value = _directory('/mnt/home/user/doc');
    expect(pane.shortPath, '/mnt/home/user/doc');
    pane.options.value.isWindows = true;
    pane.homePath = r'C:\Users\user';
    pane.directory.value = _directory(r'D:\Users\user');
    expect(pane.shortPath, r'D:\Users\user');
  });

  testWidgets('reconnect keeps the path but retires the old transfer target',
      (tester) async {
    final binding = _ReconnectBinding();
    platformFFI.setBindingForTesting(binding);
    final owner = _FakeFFI();
    final files = FileModel(WeakReference(owner));
    final remote = files.remoteController;
    final folder = _directory('/project');
    final prior = Entry()..path = '/project/old.txt';
    folder.entries.add(prior);
    remote.directory.value = folder;
    remote.selectedItems.add(prior);
    final local = Entry()..path = '/local.txt';
    files.localController.selectedItems.add(local);
    final job = files.jobController.addTransferJob(local, false)
      ..state = JobState.paused;

    final pending = remote.openDirectory('/other');
    await tester.pump();
    files.onDisconnected();
    files.onDisconnected();
    await pending;
    expect(remote.directory.value.entries, isEmpty);
    expect(remote.selectedItems.items, isEmpty);
    expect(remote.directoryData().canReceiveFiles, isFalse);
    expect(files.localController.selectedItems.items.single, local);
    expect(files.jobController.jobTable.single, job);
    expect(job.state, JobState.paused);

    final opening = remote.onReady();
    await tester.pump();
    expect(binding.reads, ['/other', '/project']);
    expect(remote.loadingDirectory.value, isTrue);
    expect(remote.directoryData().canReceiveFiles, isFalse);
    files.receiveFileDir(
        {'value': _directoryJson('/project'), 'is_local': 'false'});
    await opening;
    expect(remote.loadingDirectory.value, isFalse);
    expect(remote.directory.value.path, '/project');
    expect(remote.shortPath, '/project');
    expect(remote.directoryData().canReceiveFiles, isTrue);

    files.onDisconnected();
    final refresh = remote.refresh();
    await tester.pump();
    expect(binding.reads.last, '/project');
    files.onDisconnected();
    await refresh;
    expect(remote.loadingDirectory.value, isFalse);
    await remote.close();
    expect(binding.saved['remote_dir'], '/project');
    final next = remote.onReady();
    await tester.pump();
    expect(binding.reads.last, '/home/documents');
    files.receiveFileDir(
        {'value': _directoryJson('/home/documents'), 'is_local': 'false'});
    await next;
    expect(remote.directory.value.path, '/home/documents');
  });

  testWidgets('ready directory opens without waiting for a retry',
      (tester) async {
    platformFFI.setBindingForTesting(_DirectoryBinding());
    late final FileFetcher fetcher;
    fetcher =
        FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      fetcher.tryCompleteTask(_directoryJson(path), 'false');
    });
    final controller = _createController(fetcher);
    var ready = false;
    final opening = controller.onReady().then((_) => ready = true);
    await tester.pump();
    expect(ready, isTrue);
    expect(controller.directory.value.path, '/home/documents');
    await opening;
  });

  testWidgets(
      'recursive listing accepts a reply during dispatch and cancels on reconnect',
      (tester) async {
    final binding = _DirectoryBinding();
    platformFFI.setBindingForTesting(binding);
    final fetcher = FileFetcher(() => _sessionId);
    binding.listTree = (id) => fetcher.tryCompleteTask(
        jsonEncode({'id': id, 'path': '/folder', 'entries': []}), 'false');
    final first = expectLater(
        fetcher
            .fetchDirectoryRecursiveToRemove(41, '/folder', false, true)
            .then((d) => d.path),
        completion('/folder'));
    await tester.pump();
    binding.listTree = (_) {};
    final second = expectLater(
        fetcher.fetchDirectoryRecursiveToRemove(42, '/next', false, true),
        throwsStateError);
    fetcher.beginRemoteSession();
    await tester.pump(const Duration(seconds: 31));
    await first;
    await second;
  });

  for (final denied in [true, false]) {
    testWidgets('parent deletion waits for its own reply (denied $denied)',
        (tester) async {
      final binding = _DirectoryBinding();
      platformFFI.setBindingForTesting(binding);
      final controller = _DeletingController();
      const folder = '/dir';
      final history = ['/dir', '/dir/child', '/directory', '/other/dir'];
      controller.history.addAll(history);
      controller.selectedItems.add(Entry()
        ..entryType = 0
        ..name = 'dir'
        ..path = folder);
      binding.listTree = (id) => Timer.run(() {
            controller.fileFetcher.tryCompleteTask(
                jsonEncode({
                  'id': id,
                  'path': folder,
                  'entries': [
                    {
                      'name': 'a',
                      'entry_type': 4,
                      'size': 0,
                      'modified_time': 0
                    }
                  ]
                }),
                'false');
          });
      final removal = controller.removeAction(controller.selectedItems);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 1));
      final jobs = controller.jobController;
      final job = jobs.jobTable.single;
      final request = binding.directoryRequest;
      expect(request, isNotNull);
      expect(request, isNot(job.id));
      await jobs.jobDone({'id': '${job.id}', 'file_num': '0'});
      expect(job.state, isNot(JobState.done));
      expect(controller.history, history);
      final reply = {'id': '$request', 'file_num': '0'};
      if (denied) {
        jobs.jobError({...reply, 'err': 'Directory not empty'});
      } else {
        await jobs.jobDone(reply);
      }
      await tester.pump();
      await removal;
      expect(job.state, denied ? JobState.error : JobState.done);
      expect(
          controller.history, denied ? history : ['/directory', '/other/dir']);
      if (denied) expect(job.err, 'Directory not empty');
    });
  }

  testWidgets('overwrite choices follow their batch across interleaved prompts',
      (tester) async {
    final binding = _ConflictBinding();
    platformFFI.setBindingForTesting(binding);
    final owner = _FakeFFI();
    final model = _Conflicts(owner);
    model.jobController
      ..registerTransferConflictBatch([11, 12])
      ..registerTransferConflictBatch([21, 22]);
    final responses = Future.wait([
      model.conflict(11),
      model.conflict(21),
      model.conflict(12),
      model.conflict(22),
      model.conflict(11, 1)
    ]);
    await tester.pump();
    expect(model.prompts.length, 1);
    model.prompts.first.complete((overwrite: true, remember: true));
    await tester.pump();
    expect(model.prompts.length, 2);
    model.prompts.last.complete((overwrite: false, remember: true));
    await responses;
    expect(model.prompts.length, 2);
    expect(binding.answers, [
      (11, 0, true, true),
      (21, 0, false, true),
      (12, 0, true, true),
      (22, 0, false, true),
      (11, 1, true, true),
    ]);
    expect(binding.cancelled, isEmpty);
    owner.dialogManager.dismissAll();
  });

  testWidgets('cancelling or replacing a batch discards pending replies',
      (tester) async {
    final binding = _ConflictBinding();
    platformFFI.setBindingForTesting(binding);
    final owner = _FakeFFI();
    final model = _Conflicts(owner);
    model.jobController.registerTransferConflictBatch([11, 12]);
    final close = Future.wait([model.conflict(11), model.conflict(12)]);
    await tester.pump();
    model.prompts.single.complete(null);
    await close;
    expect(binding.cancelled, [11, 12]);
    expect(model.prompts.length, 1);
    model.jobController.registerTransferConflictBatch([11]);
    final stale = model.conflict(11);
    await tester.pump();
    model.fileFetcher.beginRemoteSession();
    model.jobController.registerTransferConflictBatch([11]);
    model.prompts.last.complete((overwrite: true, remember: true));
    await stale;
    expect(binding.answers, isEmpty);
    expect(binding.cancelled, [11, 12]);
    owner.dialogManager.dismissAll();
  });

  test('directory refresh keeps sort direction and orders ties by name',
      () async {
    late final FileFetcher fetcher;
    fetcher = FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) {
      fetcher.tryCompleteTask(
          jsonEncode({
            'id': 0,
            'path': path,
            'entries': [
              for (final item in [('b', 10), ('dir', 0), ('c', 20), ('a', 10)])
                {
                  'name': item.$1,
                  'modified_time': item.$2,
                  'size': item.$2,
                  'entry_type': item.$2 == 0 ? 0 : 4
                },
            ]
          }),
          'false');
      return Future.value();
    });
    final pane = _createController(fetcher);
    final names = () => pane.directory.value.entries.map((entry) => entry.name);
    expect(await pane.openDirectory('/files'), isTrue);
    pane.toggleSort(SortBy.size);
    expect(names(), ['dir', 'c', 'a', 'b']);
    pane.toggleSort(SortBy.size);
    expect(names(), ['dir', 'b', 'a', 'c']);
    expect(await pane.refresh(), isTrue);
    expect(names(), ['dir', 'b', 'a', 'c']);
    pane.toggleSort(SortBy.modified);
    expect(names(), ['c', 'a', 'b', 'dir']);
    pane.toggleSort(SortBy.name);
    expect(names(), ['dir', 'a', 'b', 'c']);
  });

  test('the Windows drive list keeps its drives under every sort', () {
    for (final sort in SortBy.values) {
      final directory = FileDirectory()
        ..entries = ['C:', 'D:']
            .map((name) => Entry()
              ..name = name
              ..entryType = 3)
            .toList();
      directory.changeSortStyle(sort);
      expect(directory.entries.map((entry) => entry.name),
          unorderedEquals(['C:', 'D:']),
          reason: '$sort');
    }
  });

  test('a fast remote response is matched after registration', () async {
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, __) {
        fileFetcher.tryCompleteTask(_directoryJson(path), 'false');
        return Future<void>.value();
      },
    );
    final directory = await fileFetcher.fetchDirectory('/fast', false, false);
    expect(directory.path, '/fast');
  });

  test('a resolved Home path completes the sole empty-path request', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final home = controller.openDirectory('');
    await Future<void>.delayed(Duration.zero);
    final response = _directoryJson('/home/user');
    fileFetcher.tryCompleteTask(response, 'false',
        onRemote: controller.initDirAndHome);
    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/initial');
    expect(await home, isTrue);
    expect(controller.directory.value.path, '/home/user');
    expect(sent.single.path, isEmpty);
  });

  test('an automatic response initializes Home without a pending request', () {
    final controller = _createController(FileFetcher(() => _sessionId));

    controller.initDirAndHome(_directory('/home/user'));

    expect(controller.homePath, '/home/user');
    expect(controller.directory.value.path, '/home/user');
  });

  testWidgets('shared navigation failure shows one localized, private message',
      (tester) async {
    await _showFileManagerOverlay(tester);
    final fetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final controller = _createController(fetcher);
    controller.directory.value = _directory('/start');
    final first = controller.openDirectory('/private');
    final second = controller.openDirectory('/private');
    await tester.pump();
    fetcher.tryCompleteRemoteTaskWithError('denied /private', path: '/private');
    expect(await first, isTrue);
    expect(await second, isFalse);
    await tester.pump();
    expect(folderError, findsOneWidget);
    expect(find.textContaining('/private'), findsNothing);
    expect(controller.directory.value.path, '/start');
    expect(controller.history, isEmpty);
    await tester.pump(const Duration(seconds: 3));
  });

  testWidgets('startup, refresh and expired session failures stay silent',
      (tester) async {
    await _showFileManagerOverlay(tester);
    late final FileFetcher fetcher;
    fetcher =
        FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      if (path.isEmpty) {
        fetcher.tryCompleteTask(_directoryJson('/home'), 'false');
      } else if (path != '/old-session') {
        fetcher.tryCompleteRemoteTaskWithError('denied', path: path);
      }
    });
    final controller = _createController(fetcher);
    await controller.onReady();
    expect(controller.directory.value.path, '/home');
    expect(await controller.refresh(), isFalse);
    final old = controller.openDirectory('/old-session');
    await tester.pump();
    fetcher.beginRemoteSession();
    await old;
    await tester.pump();
    expect(find.byType(Text), findsNothing);
    expect(controller.history, isEmpty);
    expect(await controller.refresh(reportErrors: true), isFalse);
    await tester.pump();
    expect(folderError, findsOneWidget);
    await tester.pump(const Duration(seconds: 3));
  });

  testWidgets('only the final startup timeout prompts a folder retry',
      (tester) async {
    await _showFileManagerOverlay(tester);
    late final FileFetcher fetcher;
    var homeReads = 0;
    fetcher =
        FileFetcher(() => _sessionId, readRemoteDirectory: (_, path, __) async {
      if (path.isNotEmpty) {
        fetcher.tryCompleteRemoteTaskWithError('denied', path: path);
      } else {
        homeReads++;
      }
    });
    final controller = _createController(fetcher);
    final opening = controller.onReady();
    await tester.pump();
    expect(homeReads, 1);
    await tester.pump(const Duration(seconds: 30));
    await tester.pump(const Duration(seconds: 1));
    expect(homeReads, 2);
    expect(find.byType(Text), findsNothing);
    await tester.pump(const Duration(seconds: 30));
    await opening;
    await tester.pump();
    expect(find.text('[Folder request timed out. Refresh or reconnect.]'),
        findsOneWidget);
    expect(find.byType(Text), findsOneWidget);
    expect(controller.directory.value.path, isEmpty);

    final retry = controller.refresh(reportErrors: true);
    fetcher.tryCompleteTask(_directoryJson('/home'), 'false');
    expect(await retry, isTrue);
    expect(controller.directory.value.path, '/home');
    await tester.pump(const Duration(seconds: 3));
  });

  testWidgets('back keeps its target until a retry succeeds', (tester) async {
    await _showFileManagerOverlay(tester);
    final fetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final controller = _createController(fetcher);
    controller.directory.value = _directory('/start');
    final next = controller.openDirectory('/next');
    fetcher.tryCompleteTask(_directoryJson('/next'), 'false');
    expect(await next, isTrue);
    expect(controller.history, ['/start']);

    controller.goBack();
    fetcher.tryCompleteRemoteTaskWithError('denied', path: '/start');
    await tester.pumpAndSettle();
    expect(folderError, findsOneWidget);
    expect(controller.directory.value.path, '/next');
    expect(controller.history, ['/start']);
    await tester.pump(const Duration(seconds: 3));

    controller.goBack();
    fetcher.tryCompleteTask(_directoryJson('/start'), 'false');
    await tester.pump();
    expect(controller.directory.value.path, '/start');
    expect(controller.history, isEmpty);
    expect(find.byType(Text), findsNothing);
  });

  test('a read error completes the sole pending request', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final request = fileFetcher.fetchDirectory('/denied', false, false);
    await Future<void>.delayed(Duration.zero);
    final expectation = expectLater(request, throwsA('permission denied'));

    fileFetcher.tryCompleteRemoteTaskWithError('permission denied');

    await expectation;
    expect(fileFetcher.hasPendingRemoteRead('/denied'), isFalse);
  });

  test('directory errors complete only the requested path and operation',
      () async {
    final fetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final first = fetcher.fetchDirectory('/denied', false, false);
    final second = fetcher.fetchDirectory('/open', false, false);
    final scan = Completer<List<FileDirectory>>();
    fetcher.remoteEmptyDirsTasks['/denied'] = scan;
    final firstFailed = expectLater(first, throwsA('permission denied'));
    final scanFailed = expectLater(scan.future, throwsA('permission denied'));
    final reply = jsonEncode({'path': '/denied', 'error': 'permission denied'});

    expect(fetcher.tryCompleteRemoteTaskWithError('old peer'), isFalse);
    fetcher.tryCompleteTask(reply, 'false');
    await firstFailed;
    expect(scan.isCompleted, isFalse);
    expect(fetcher.hasPendingRemoteRead('/denied'), isFalse);
    fetcher.tryCompleteTask(reply, 'false');
    expect(fetcher.hasPendingRemoteRead('/open'), isTrue);
    fetcher.tryCompleteEmptyDirsTask(reply, 'false');
    await scanFailed;
    expect(fetcher.remoteEmptyDirsTasks, isEmpty);
    fetcher.tryCompleteTask(_directoryJson('/open'), 'false');
    expect((await second).path, '/open');
  });

  test('same-path requests share the pending read', () async {
    final sent = <_SentRead>[];
    late final FileFetcher fileFetcher;
    fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final first = controller.openDirectory('/same');
    final waiting = controller.openDirectory('/same');

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.path), ['/same']);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect(await first, isTrue);
    await Future<void>.delayed(Duration.zero);

    expect(sent.map((request) => request.path), ['/same']);
    expect(await waiting, isTrue);
    expect(controller.directory.value.path, '/same');
  });

  test('same-path requests with different hidden options are serialized',
      () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );

    final first = fileFetcher.fetchDirectory('/same', false, false);
    final second = fileFetcher.fetchDirectory('/same', false, true);

    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await first).path, '/same');
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);

    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await second).path, '/same');
  });

  test('session invalidation cancels active and waiting reads', () async {
    final sent = <_SentRead>[];
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, path, includeHidden) async {
        sent.add(_SentRead(path, includeHidden));
      },
    );
    final first = fileFetcher.fetchDirectory('/same', false, false);
    final waiting = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    final firstError = expectLater(first, throwsA(isA<StateError>()));
    final waitingError = expectLater(waiting, throwsA(isA<StateError>()));

    fileFetcher.beginRemoteSession();

    await firstError;
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false]);
    await waitingError;
    expect(fileFetcher.hasPendingRemoteRead('/same'), isFalse);
    final replacement = fileFetcher.fetchDirectory('/same', false, true);
    await Future<void>.delayed(Duration.zero);
    expect(sent.map((request) => request.includeHidden), [false, true]);
    fileFetcher.tryCompleteTask(_directoryJson('/same'), 'false');
    expect((await replacement).path, '/same');
  });

  test('navigation ignores stale directory responses', () async {
    final fileFetcher = FileFetcher(
      () => _sessionId,
      readRemoteDirectory: (_, __, ___) async {},
    );
    final controller = _createController(fileFetcher);
    controller.directory.value = _directory('/initial');

    final stale = controller.openDirectory('/stale');
    final latest = controller.openDirectory('/latest');
    await Future<void>.delayed(Duration.zero);

    fileFetcher.tryCompleteTask(_directoryJson('/latest'), 'false');
    expect(await latest, isTrue);
    fileFetcher.tryCompleteTask(_directoryJson('/stale'), 'false');
    expect(await stale, isTrue);

    expect(controller.directory.value.path, '/latest');
    expect(controller.history, ['/initial']);
  });
}
