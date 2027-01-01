import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:path/path.dart' as p;

import 'package:flutter_hbb/generated_bridge.dart';
import 'package:flutter_hbb/models/file_model.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:uuid/uuid.dart';

final _sessionId = UuidValue('00000000-0000-4000-8000-000000000001');

class _Binding extends Fake implements RustdeskImpl {
  final sent = <String>[];
  final created = <String>[];
  late JobController jobs;
  bool failCreation = false;
  bool? hiddenFolders;
  final transfers =
      <({bool download, bool folder, bool hidden, String path})>[];
  final targets = <bool>[];
  final done = <Future<bool>>[];
  int nextId = 0;

  @override
  String mainGetCommonSync({required String key, dynamic hint}) =>
      '${++nextId}';

  @override
  int versionToNumber({required String v, dynamic hint}) =>
      v == '1.3.3' ? 1 : 2;

  @override
  Future<void> sessionSendFiles({
    required UuidValue sessionId,
    required int actId,
    required String path,
    required String to,
    required int fileNum,
    required bool includeHidden,
    required bool isRemote,
    required bool isDir,
    dynamic hint,
  }) async {
    sent.add(to);
    transfers.add(
        (download: isRemote, folder: isDir, hidden: includeHidden, path: path));
    done.add(jobs.jobDone({'id': '$actId', 'file_num': '0'}));
  }

  @override
  Future<void> sessionCreateDir({
    required UuidValue sessionId,
    required int actId,
    required String path,
    required bool isRemote,
    dynamic hint,
  }) async {
    targets.add(isRemote);
    created.add(path);
    final event = {'id': '$actId', 'file_num': '-1'};
    if (failCreation) {
      jobs.jobError({...event, 'err': 'Denied'});
    } else {
      await jobs.jobDone(event);
    }
  }

  @override
  Future<String> sessionReadLocalEmptyDirsRecursiveSync({
    required UuidValue sessionId,
    required String path,
    required bool includeHidden,
    dynamic hint,
  }) async {
    hiddenFolders = includeHidden;
    return jsonEncode([
      {'id': 0, 'path': p.join(path, '空'), 'entries': []}
    ]);
  }

  @override
  Future<void> sessionCancelJob({
    required UuidValue sessionId,
    required int actId,
    dynamic hint,
  }) async {}
}

class _Session extends Fake implements FFI {
  @override
  final String id = 'download-test';
  @override
  UuidValue get sessionId => _sessionId;
  @override
  late final ffiModel = FfiModel(WeakReference(this));
}

class _Fetcher extends FileFetcher {
  _Fetcher() : super(() => _sessionId);
  List<String> emptyDirectories = [];

  @override
  Future<List<FileDirectory>> readEmptyDirs(
          String path, bool isLocal, bool showHidden) async =>
      emptyDirectories.map((path) => FileDirectory()..path = path).toList();
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  late _Binding binding;
  late _Session session;
  late _Fetcher fetcher;
  late FileController controller;
  late DirectoryData destination;

  setUp(() {
    binding = _Binding();
    platformFFI.setBindingForTesting(binding);
    session = _Session();
    session.ffiModel.pi.version = '1.5.1';
    fetcher = _Fetcher();
    destination =
        DirectoryData(FileDirectory()..path = '/downloads', DirectoryOptions());
    controller = FileController(
      isLocal: false,
      getSessionID: () => _sessionId,
      rootState: WeakReference(session),
      jobController: JobController(() => _sessionId, () => null),
      fileFetcher: fetcher,
      getOtherSideDirectoryData: () => destination,
    );
    controller.directory.value.path = '/remote';
    binding.jobs = controller.jobController;
  });

  tearDown(() => session.ffiModel.dispose());

  Future<void> download(String name, {bool directory = false}) async {
    final entry = Entry()
      ..name = name
      ..path = '/remote/$name'
      ..entryType = directory ? 0 : 4;
    final items = SelectedItems(isLocal: false)..add(entry);
    await controller.sendFiles(items, destination);
  }

  test('downloads refuse peer listing names that escape the local folder',
      () async {
    await download('report.txt');
    expect(binding.sent, ['/downloads/report.txt']);
    expect(binding.transfers.single.download, isTrue);
    binding.sent.clear();
    for (final windows in [false, true]) {
      destination.options.isWindows = windows;
      destination.directory.path = windows ? r'C:\downloads' : '/downloads';
      for (final name in [
        '../outside.txt',
        '/outside.txt',
        '.',
        '..',
        '',
        'bad\x00name',
        if (windows) ...[r'..\outside.txt', r'C:\outside.txt', r'\\host\share'],
      ]) {
        await download(name);
        expect(binding.sent, isEmpty, reason: name);
        expect(controller.jobController.jobTable.last.state, JobState.error);
      }
    }
    await controller.jobController.jobDone({
      'id': '${controller.jobController.jobTable.last.id}',
      'file_num': '0',
    });
    expect(controller.jobController.jobTable.last.state, JobState.error);
  });

  test('empty-directory downloads reject paths outside the selected folder',
      () async {
    for (final path in ['/remote/other/empty', '/remote/docs/../out']) {
      fetcher.emptyDirectories = ['/remote/docs/ok', path];
      await download('docs', directory: true);
      expect(binding.created, isEmpty, reason: path);
      expect(controller.jobController.jobTable.last.state, JobState.error);
    }
    fetcher.emptyDirectories = ['/remote/docs', '/remote/docs/sub/empty'];
    await download('docs', directory: true);
    expect(binding.created, ['/downloads/docs', '/downloads/docs/sub/empty']);
    expect(binding.targets, [false, false]);
    expect(await binding.done.last, isTrue);
  });

  test('early file completion cannot hide a failed subfolder', () async {
    binding.failCreation = true;
    fetcher.emptyDirectories = ['/remote/docs/subdir'];
    await download('docs', directory: true);
    expect(await binding.done.single, isFalse);
    final job = binding.jobs.jobTable.single;
    expect(job.state, JobState.error);
    expect(job.err, 'Denied');
    expect(binding.jobs.hasTransferConflictJob(job.id), isFalse);
  });

  test(
      'a new session cancels a pending folder action and ignores its late result',
      () async {
    final jobs = binding.jobs;
    final started = Completer<int>();
    final action = jobs.fileAction((id) async => started.complete(id));
    final id = await started.future;
    final cancelled = expectLater(action, throwsStateError);
    jobs.cancelFileActions();
    await cancelled;
    expect(await jobs.jobDone({'id': '$id', 'file_num': '-1'}), isFalse);
  });

  test('dropping a folder and file uploads to the original remote pane',
      () async {
    final root = await Directory.systemTemp.createTemp('transfer-drop-');
    addTearDown(() => root.delete(recursive: true));
    final folder = await Directory(p.join(root.path, '资料')).create();
    await Directory(p.join(folder.path, '空')).create();
    final report = await File(p.join(root.path, '表格.csv')).writeAsString('标题');
    final model = FileModel(WeakReference(session));
    binding.jobs = model.jobController;
    model.localController.options.value
      ..isWindows = Platform.isWindows
      ..showHidden = true;
    model.remoteController.options.value.isWindows = true;
    model.remoteController.directory.value.path = r'C:\backup';
    final send =
        model.uploadDroppedFiles([folder.path, report.path, report.path]);
    model.remoteController.directory.value = FileDirectory()
      ..path = r'C:\other';
    await send;
    expect(binding.sent, [r'C:\backup\资料', r'C:\backup\表格.csv']);
    expect(binding.transfers, [
      (download: false, folder: true, hidden: true, path: folder.path),
      (download: false, folder: false, hidden: true, path: report.path),
    ]);
    expect(binding.created, [r'C:\backup\资料\空']);
    expect(binding.targets, [true]);
    expect(binding.hiddenFolders, isTrue);
    expect(await Future.wait(binding.done), [true, true]);
    expect(binding.jobs.jobTable.last.totalSize, await report.length());
    binding.sent.clear();
    final stale = model.uploadDroppedFiles([folder.path]);
    model.fileFetcher.beginRemoteSession();
    await stale;
    expect(binding.sent, isEmpty);
  });

  test('empty-directory downloads refuse existing local links', () async {
    final temporary =
        await Directory.systemTemp.createTemp('rustdesk_download_');
    addTearDown(() => temporary.delete(recursive: true));
    final outside = await Directory(p.join(temporary.path, 'outside')).create();
    final downloads =
        await Directory(p.join(temporary.path, 'downloads')).create();
    final link = Link(p.join(downloads.path, 'docs'));
    try {
      await link.create(outside.path);
    } on FileSystemException catch (error) {
      if (!Platform.isWindows || error.osError?.errorCode != 1314) rethrow;
      // Standard Windows accounts can create a junction without symlink rights.
      final result = await Process.run(
        'cmd.exe',
        ['/d', '/c', 'mklink', '/J', r'downloads\docs', 'outside'],
        workingDirectory: temporary.path,
      );
      expect(result.exitCode, 0, reason: result.stderr.toString());
    }
    expect(await FileSystemEntity.type(link.path, followLinks: false),
        FileSystemEntityType.link);
    expect(await Directory(link.path).exists(), isTrue);
    destination.directory.path = downloads.path;
    destination.options.isWindows = Platform.isWindows;
    fetcher.emptyDirectories = ['/remote/docs/empty'];
    await download('docs', directory: true);
    expect(binding.created, isEmpty);
    expect(controller.jobController.jobTable.last.state, JobState.error);
  });
}
