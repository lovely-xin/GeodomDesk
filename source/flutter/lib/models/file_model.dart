import 'dart:async';
import 'dart:convert';
import 'dart:io' show FileStat, FileSystemEntityType;

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/utils/download_paths.dart';
import 'package:get/get.dart';
import 'package:path/path.dart' as path;
import 'package:flutter_hbb/web/dummy.dart'
    if (dart.library.html) 'package:flutter_hbb/web/web_unique.dart';

import '../consts.dart';
import '../utils/android_documents.dart';
import 'model.dart';
import 'platform_model.dart';

enum SortBy {
  name,
  type,
  modified,
  size;

  bool get defaultAscending => this == name || this == type;

  @override
  String toString() {
    final str = this.name.toString();
    return "${str[0].toUpperCase()}${str.substring(1)}";
  }
}

class JobID {
  int _count = 0;
  int next() {
    try {
      if (!isWeb) {
        String v = bind.mainGetCommonSync(key: 'transfer-job-id');
        return int.parse(v);
      }
    } catch (e) {
      debugPrint("Failed to get transfer job id: $e");
    }
    // Finally increase the count if on the web or if failed to get the id.
    _count++;
    return _count;
  }
}

typedef GetSessionID = SessionID Function();
typedef GetDialogManager = OverlayDialogManager? Function();
typedef ReadRemoteDirectory = Future<void> Function(
    SessionID sessionId, String path, bool includeHidden);

const _kRemoteReadDirTimeout = Duration(seconds: 30);
const _kRemoteSessionChangedError =
    'Remote directory read cancelled because the session changed';

// Native callbacks may run before the bridge finishes dispatching. Install
// the waiter first and keep late dispatch errors scoped to their request.
Future<T> _requestFileReply<K, T>(
    Map<K, Completer<T>> tasks, K key, Future<void> Function() send) async {
  if (tasks.containsKey(key)) {
    throw StateError('File request already pending');
  }
  final task = Completer<T>();
  tasks[key] = task;
  void fail(Object error, StackTrace stack) {
    if (!identical(tasks[key], task)) return;
    tasks.remove(key);
    task.completeError(error, stack);
  }

  final timer = Timer(
      _kRemoteReadDirTimeout,
      () =>
          fail(TimeoutException('File request timed out'), StackTrace.current));
  try {
    unawaited(Future<void>.sync(send).catchError(fail));
    return await task.future;
  } finally {
    timer.cancel();
  }
}

class FileModel {
  final WeakReference<FFI> parent;
  late final FileFetcher fileFetcher;
  late final JobController jobController;

  late final FileController localController;
  late final FileController remoteController;

  late final GetSessionID getSessionID;
  late final GetDialogManager getDialogManager;
  SessionID get sessionId => getSessionID();
  Future<void> _confirmations = Future.value();

  FileModel(this.parent) {
    getSessionID = () => parent.target!.sessionId;
    getDialogManager = () => parent.target?.dialogManager;
    fileFetcher = FileFetcher(getSessionID);
    jobController = JobController(getSessionID, getDialogManager);
    localController = FileController(
        isLocal: true,
        getSessionID: getSessionID,
        rootState: parent,
        jobController: jobController,
        fileFetcher: fileFetcher,
        getOtherSideDirectoryData: () => remoteController.directoryData());
    remoteController = FileController(
        isLocal: false,
        getSessionID: getSessionID,
        rootState: parent,
        jobController: jobController,
        fileFetcher: fileFetcher,
        getOtherSideDirectoryData: () => localController.directoryData());
  }

  // Invalidate replies and prompts without losing the paths or paused jobs
  // that belong to the next connection to the same peer.
  void _cancelPendingRequests() {
    fileFetcher.beginRemoteSession();
    jobController.cancelFileActions();
    _confirmations = Future.value();
  }

  void onDisconnected() {
    _cancelPendingRequests();
    remoteController._suspendDirectory();
  }

  Future<void> onReady() async {
    _cancelPendingRequests();
    await Future.wait([
      if (!isWeb) localController.onReady(),
      remoteController.onReady(),
    ]);
  }

  Future<void> close({bool dismissDialogs = true}) async {
    _cancelPendingRequests();
    if (dismissDialogs) parent.target?.dialogManager.dismissAll();
    await Future.wait(
        [if (!isWeb) localController.close(), remoteController.close()]);
  }

  Future<void> refreshAll() async {
    final current = fileFetcher.sessionGuard();
    if (!isWeb) await localController.refresh();
    if (current()) await remoteController.refresh();
  }

  void receiveFileDir(Map<String, dynamic> evt) {
    fileFetcher.tryCompleteTask(evt['value'], evt['is_local'],
        onRemote: remoteController.initDirAndHome);
  }

  void receiveEmptyDirs(Map<String, dynamic> evt) {
    fileFetcher.tryCompleteEmptyDirsTask(evt['value'], evt['is_local']);
  }

  // Directory listing precedes creation of its delete job. A denial must
  // also wake the listing request when the job table has no entry yet.
  void handleJobError(Map<String, dynamic> evt) {
    final id = int.tryParse(evt['id']?.toString() ?? '');
    if (id != null) {
      final err = evt['err']?.toString() ?? 'Unknown error';
      if (id == 0) {
        fileFetcher.tryCompleteRemoteTaskWithError(err);
      } else {
        fileFetcher.tryCompleteRecursiveTaskWithError(id, err);
      }
    }
    jobController.jobError(evt);
  }

  Future<void> postOverrideFileConfirm(Map<String, dynamic> evt) {
    final id = int.tryParse(evt['id']?.toString() ?? '');
    final index = int.tryParse(evt['file_num']?.toString() ?? '');
    final batch = jobController._transferBatches[id];
    final dialogs = getDialogManager();
    if (id == null || index == null || batch == null || dialogs == null) {
      return Future.value();
    }

    // Serialize prompts, not transfers. A reconnect can reuse both the tab and
    // the job ID before the previous dialog has been dismissed.
    final sameSession = fileFetcher.sessionGuard();
    final connected = dialogs.sessionGuard(sameAttempt: true);
    bool active() =>
        sameSession() &&
        connected() &&
        identical(jobController._transferBatches[id], batch);

    return _confirmations = _confirmations.then((_) async {
      if (!active()) return;
      try {
        var overwrite = batch.overwrite;
        if (overwrite == null) {
          final choice = await showFileConfirmDialog(translate("Overwrite"),
              "${evt['read_path']}", true, evt['is_identical'] == "true");
          if (!active()) return;
          if (choice == null) {
            await jobController.cancelTransferConflictBatch(id);
            return;
          }
          overwrite = choice.overwrite;
          if (choice.remember) batch.overwrite = overwrite;
        }
        await bind.sessionSetConfirmOverrideFile(
            sessionId: sessionId,
            actId: id,
            fileNum: index,
            needOverride: overwrite,
            remember: batch.overwrite != null,
            isUpload: evt['is_upload'] == "true");
      } catch (_) {
        if (!active()) return;
        jobController
            .jobError({'id': '$id', 'file_num': '$index', 'err': 'Failed'});
        try {
          await jobController.cancelJob(id);
        } catch (_) {
          debugPrint(
              'Could not cancel a transfer after a confirmation failed.');
        }
      }
    });
  }

  Future<({bool overwrite, bool remember})?> showFileConfirmDialog(
      String title, String content, bool showCheckbox, bool isIdentical) async {
    var remember = false;
    return await getDialogManager()?.show<({bool overwrite, bool remember})>(
        (setState, close, context) {
      void cancel() => close();
      void submit() => close((overwrite: true, remember: remember));
      return CustomAlertDialog(
        title: Row(
          children: [
            const Icon(Icons.warning_rounded, color: Colors.red),
            Text(title).paddingOnly(
              left: 10,
            ),
          ],
        ),
        contentBoxConstraints:
            BoxConstraints(minHeight: 100, minWidth: 400, maxWidth: 400),
        content: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(translate("This file exists, skip or overwrite this file?"),
                  style: const TextStyle(fontWeight: FontWeight.bold)),
              const SizedBox(height: 5),
              Text(content),
              Offstage(
                offstage: !isIdentical,
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    const SizedBox(height: 12),
                    Text(translate("identical_file_tip"),
                        style: const TextStyle(fontWeight: FontWeight.w500))
                  ],
                ),
              ),
              showCheckbox
                  ? CheckboxListTile(
                      contentPadding: const EdgeInsets.all(0),
                      dense: true,
                      controlAffinity: ListTileControlAffinity.leading,
                      title: Text(
                        translate("Do this for all conflicts"),
                      ),
                      value: remember,
                      onChanged: (v) {
                        if (v == null) return;
                        setState(() => remember = v);
                      },
                    )
                  : const SizedBox.shrink()
            ]),
        actions: [
          dialogButton(
            "Cancel",
            icon: Icon(Icons.close_rounded),
            onPressed: cancel,
            isOutline: true,
          ),
          dialogButton(
            "Skip",
            icon: Icon(Icons.navigate_next_rounded),
            onPressed: () => close((overwrite: false, remember: remember)),
            isOutline: true,
          ),
          dialogButton(
            "OK",
            icon: Icon(Icons.done_rounded),
            onPressed: submit,
          ),
        ],
        onSubmit: submit,
        onCancel: cancel,
      );
    }, useAnimation: false);
  }

  Future<void> uploadDroppedFiles(Iterable<String> paths) async {
    final current = fileFetcher.sessionGuard();
    final destination = remoteController.directoryData();
    if (!destination.canReceiveFiles) {
      showToast(translate('Choose folder'));
      return;
    }
    // Remember where the user dropped the selection, even if a pane changes
    // while the OS is reading a slow network drive.
    final items = SelectedItems(isLocal: true);
    for (final file in paths.toSet()) {
      final stat = await FileStat.stat(file);
      if (!current()) return;
      final folder = stat.type == FileSystemEntityType.directory;
      if (!folder && stat.type != FileSystemEntityType.file) {
        showToast("${translate('Failed')}: ${path.basename(file)}");
        continue;
      }
      items.items.add(Entry()
        ..path = file
        ..name = path.basename(file)
        ..entryType = folder ? 0 : 4
        ..size = folder ? 0 : stat.size);
    }
    if (items.items.isNotEmpty)
      await localController.sendFiles(items, destination);
  }

  void onSelectedFiles(dynamic obj) {
    localController.selectedItems.clear();

    try {
      int handleIndex = int.parse(obj['handleIndex']);
      final file = jsonDecode(obj['file']);
      var entry = Entry.fromJson(file);
      entry.path = entry.name;
      final otherSideData = remoteController.directoryData();
      if (!otherSideData.canReceiveFiles) {
        showToast(translate('Choose folder'));
        return;
      }
      final toPath = otherSideData.directory.path;
      final isWindows = otherSideData.options.isWindows;
      final showHidden = localController.options.value.showHidden;
      final jobID = jobController.addTransferJob(entry, false).id;
      jobController.registerTransferConflictBatch([jobID],
          batchId: int.tryParse(obj['batchId']?.toString() ?? ''));
      webSendLocalFiles(
        handleIndex: handleIndex,
        actId: jobID,
        path: entry.path,
        to: PathUtil.join(toPath, entry.name, isWindows),
        fileNum: 0,
        includeHidden: showHidden,
        isRemote: false,
      );
    } catch (e) {
      debugPrint('Invalid file selection');
    }
  }

  void sendEmptyDirs(dynamic obj) {
    late final List<dynamic> emptyDirs;
    try {
      emptyDirs = jsonDecode(obj['dirs'] as String);
    } catch (e) {
      debugPrint("Invalid directory selection");
      return;
    }
    final otherSideData = remoteController.directoryData();
    if (!otherSideData.canReceiveFiles) return;
    final toPath = otherSideData.directory.path;
    final isPeerWindows = otherSideData.options.isWindows;

    final isLocalWindows = isWindows || isWebOnWindows;
    for (var dir in emptyDirs) {
      if (isLocalWindows != isPeerWindows) {
        dir = PathUtil.convert(dir, isLocalWindows, isPeerWindows);
      }
      var peerPath = PathUtil.join(toPath, dir, isPeerWindows);
      unawaited(remoteController.createDirWithRemote(peerPath, true).catchError(
          (Object error) => showToast(translate(error.toString()))));
    }
  }
}

class DirectoryData {
  final DirectoryOptions options;
  final FileDirectory directory;

  bool get canReceiveFiles =>
      directory.path.isNotEmpty &&
      !(options.isWindows && directory.path == '/');
  DirectoryData(this.directory, this.options);
}

enum _DirectoryRead { open, replace, back, background }

class FileController {
  final bool isLocal;
  final GetSessionID getSessionID;
  SessionID get sessionId => getSessionID();

  final FileFetcher fileFetcher;

  final options = DirectoryOptions().obs;
  final directory = FileDirectory().obs;
  final loadingDirectory = false.obs;
  String _resumePath = '';

  final history = RxList<String>.empty(growable: true);
  final sort = (by: SortBy.name, ascending: true).obs;
  // Incremented for each navigation; only the latest generation applies results.
  int _directoryRequestGeneration = 0;
  final JobController jobController;
  final WeakReference<FFI> rootState;

  final DirectoryData Function() getOtherSideDirectoryData;
  late final SelectedItems selectedItems = SelectedItems(isLocal: isLocal);

  FileController(
      {required this.isLocal,
      required this.getSessionID,
      required this.rootState,
      required this.jobController,
      required this.fileFetcher,
      required this.getOtherSideDirectoryData});

  String get homePath => options.value.home;
  set homePath(String path) => options.value.home = path;
  OverlayDialogManager? get dialogManager => rootState.target?.dialogManager;

  bool _isPathAllowed(String candidate) {
    if (!isAndroid || !isLocal) return true;
    if (AndroidDocuments.isPath(candidate)) return true;
    if (homePath.isEmpty || candidate.isEmpty) return false;
    final home = PathUtil.posixContext.normalize(homePath);
    final target = PathUtil.posixContext.normalize(candidate);
    return target == home || PathUtil.posixContext.isWithin(home, target);
  }

  String get shortPath {
    final current = directory.value.path;
    final home = homePath;
    if (home.isEmpty || current.isEmpty) return current;
    final paths = options.value.isWindows
        ? PathUtil.windowsContext
        : PathUtil.posixContext;
    if (paths.equals(home, current)) return '';
    return paths.isWithin(home, current)
        ? paths.relative(current, from: home)
        : current;
  }

  DirectoryData directoryData() {
    return DirectoryData(directory.value, options.value);
  }

  // Remember where to resume without treating a stale listing as a live
  // transfer target. An error and its reconnect can both suspend the pane.
  void _suspendDirectory() {
    _directoryRequestGeneration++;
    loadingDirectory.value = false;
    selectedItems.clear();
    if (directory.value.path.isNotEmpty) {
      _resumePath = directory.value.path;
      directory.value = FileDirectory();
    }
    homePath = '';
  }

  String get _preferredPath =>
      directory.value.path.isEmpty ? _resumePath : directory.value.path;

  Future<void> _restoreWorkspaceHome(String savedDir) async {
    if (savedDir.isEmpty || AndroidDocuments.isPath(savedDir)) return;
    final workspace = await AndroidDocuments.workspace();
    if (PathUtil.posixContext.equals(workspace, savedDir) ||
        PathUtil.posixContext.isWithin(workspace, savedDir)) {
      homePath = workspace;
    }
  }

  Future<void> onReady() async {
    final current = fileFetcher.sessionGuard();
    final generation = _directoryRequestGeneration;
    if (isLocal) {
      final home = await bind.mainGetHomeDir();
      if (!current()) return;
      options.value.home = home;
    }
    options.value.isWindows = isLocal
        ? isWindows
        : rootState.target?.ffiModel.pi.platform == kPeerPlatformWindows;
    final settings = await Future.wait([
      bind.sessionGetPeerOption(
          sessionId: sessionId,
          name: isLocal ? "local_show_hidden" : "remote_show_hidden"),
      bind.sessionGetPeerOption(
          sessionId: sessionId, name: isLocal ? "local_dir" : "remote_dir"),
    ]);
    if (!current() || generation != _directoryRequestGeneration) return;
    options.value.showHidden = settings.first.isNotEmpty;
    var savedDir = settings.last;
    if (isAndroid && isLocal) await _restoreWorkspaceHome(savedDir);
    if (savedDir.isNotEmpty && !_isPathAllowed(savedDir)) {
      savedDir = options.value.home;
      await bind.sessionPeerOption(
          sessionId: sessionId, name: "local_dir", value: savedDir);
    }
    Future<bool> tryOpenReadyDirs({bool lastAttempt = false}) async {
      final dirs = <String>{
        if (_preferredPath.isNotEmpty) _preferredPath,
        if (savedDir.isNotEmpty) savedDir,
        options.value.home,
      };
      for (final dir in dirs) {
        if (isAndroid && isLocal) await _restoreWorkspaceHome(dir);
        if (!current()) return true;
        final reportError =
            lastAttempt && dir == dirs.last && directory.value.path.isEmpty;
        if (await _openDirectoryPath(dir,
            mode: reportError
                ? _DirectoryRead.replace
                : _DirectoryRead.background)) {
          final documentRoot = RegExp(r'^/@rustdesk/tree/[^/]+/[^/]+')
              .stringMatch(directory.value.path);
          if (isLocal && documentRoot != null) {
            homePath = documentRoot;
          }
          return true;
        }
      }
      return false;
    }

    if (await tryOpenReadyDirs() || !current()) return;
    final tried = _directoryRequestGeneration;
    await Future.delayed(const Duration(seconds: 1));
    if (current() && tried == _directoryRequestGeneration) {
      // The peer may become ready during the reconnect delay, so retry the
      // same candidates instead of only retrying the default home directory.
      await tryOpenReadyDirs(lastAttempt: true);
    }
  }

  Future<void> close() async {
    _directoryRequestGeneration++;
    loadingDirectory.value = false;
    final path = _preferredPath;
    _resumePath = '';
    final showHidden = options.value.showHidden;
    directory.value.clear();
    options.value.clear();
    selectedItems.clear();
    history.clear();
    // An unapproved connection has not read the saved preferences.
    if (path.isEmpty) return;
    final side = isLocal ? 'local' : 'remote';
    await Future.wait([
      bind.sessionPeerOption(
          sessionId: sessionId, name: '${side}_dir', value: path),
      bind.sessionPeerOption(
          sessionId: sessionId,
          name: '${side}_show_hidden',
          value: showHidden ? 'Y' : ''),
    ]);
  }

  void toggleShowHidden({bool? showHidden}) {
    options.value.showHidden = showHidden ?? !options.value.showHidden;
    refresh();
  }

  void toggleSort(SortBy by) {
    final current = sort.value;
    final ascending =
        current.by == by ? !current.ascending : by.defaultAscending;
    sort.value = (by: by, ascending: ascending);
    directory.update((dir) => dir?.changeSortStyle(by, ascending: ascending));
  }

  void _format(FileDirectory dir) {
    final order = sort.value;
    dir.format(options.value.isWindows,
        sort: order.by, ascending: order.ascending);
  }

  Future<bool> refresh({bool reportErrors = false}) {
    // "." can be both a refresh command and a real remote directory path.
    // Refresh must bypass openDirectory's command dispatch to avoid recursion.
    return _openDirectoryPath(_preferredPath,
        mode:
            reportErrors ? _DirectoryRead.replace : _DirectoryRead.background);
  }

  Future<bool> openDirectory(String path, {bool isBack = false}) async {
    if (!isBack && path == ".") {
      return refresh(reportErrors: true);
    }
    if (!isBack && path == "..") {
      return _goToParentDirectory();
    }
    return _openDirectoryPath(path,
        mode: isBack ? _DirectoryRead.replace : _DirectoryRead.open);
  }

  Future<bool> _openDirectoryPath(String path,
      {_DirectoryRead mode = _DirectoryRead.open}) async {
    final requestedPath = path;
    void reportFailure([Object? error]) {
      if (mode == _DirectoryRead.background) return;
      if (error is TimeoutException) {
        showToast(translate('Folder request timed out. Refresh or reconnect.'));
      } else if (error != null &&
          isAndroid &&
          isLocal &&
          AndroidDocuments.isPath(path)) {
        showToast(error.toString());
      } else {
        showToast(translate(
            'Could not open the folder. Check permissions and try again.'));
      }
    }

    if (!_isPathAllowed(path)) {
      reportFailure();
      return false;
    }
    final current = fileFetcher.sessionGuard();
    final requestGeneration = ++_directoryRequestGeneration;
    final showHidden = options.value.showHidden;
    final isWindows = options.value.isWindows;
    // process /C:\ -> C:\ on Windows
    if (isWindows && path.length > 1 && path[0] == '/') {
      path = path.substring(1);
      if (path[path.length - 1] != '\\') {
        path = "$path\\";
      }
    }
    loadingDirectory.value = directory.value.path.isEmpty;
    try {
      final fd = await fileFetcher.fetchDirectory(path, isLocal, showHidden);
      if (!current() || requestGeneration != _directoryRequestGeneration) {
        return true;
      }
      _format(fd);
      selectedItems.reconcile(fd.entries);
      // Commit history only after the latest request actually changed the pane.
      if (mode == _DirectoryRead.open &&
          directory.value.path.isNotEmpty &&
          directory.value.path != fd.path) {
        pushHistory();
      } else if (mode == _DirectoryRead.back &&
          history.isNotEmpty &&
          history.last == requestedPath) {
        history.removeLast();
      }
      if (!isLocal && path.isEmpty) homePath = fd.path;
      _resumePath = '';
      directory.value = fd;
      return true;
    } catch (e) {
      if (!current() || requestGeneration != _directoryRequestGeneration) {
        return true;
      }
      reportFailure(e);
      return false;
    } finally {
      if (requestGeneration == _directoryRequestGeneration) {
        loadingDirectory.value = false;
      }
    }
  }

  void pushHistory() {
    if (history.isNotEmpty && history.last == directory.value.path) {
      return;
    }
    history.add(directory.value.path);
  }

  void goToHomeDirectory() {
    openDirectory(isLocal ? homePath : '');
  }

  void goBack() {
    while (history.isNotEmpty &&
        (history.last.isEmpty || history.last == directory.value.path)) {
      history.removeLast();
    }
    if (history.isEmpty) return;
    unawaited(_openDirectoryPath(history.last, mode: _DirectoryRead.back)
        .then<void>((_) {}));
  }

  void goToParentDirectory() {
    unawaited(_goToParentDirectory().then<void>((_) {}));
  }

  Future<bool> _goToParentDirectory() async {
    if (AndroidDocuments.isRoot(directory.value.path)) {
      return false;
    }
    final isWindows = options.value.isWindows;
    final dirPath = directory.value.path;
    var parent = PathUtil.dirname(dirPath, isWindows);
    if (!_isPathAllowed(parent)) {
      return true;
    }
    // specially for C:\, D:\, goto '/'
    if (parent == dirPath && isWindows) {
      return _openDirectoryPath('/');
    }
    return _openDirectoryPath(parent);
  }

  void initDirAndHome(FileDirectory fd) {
    if (fd.id > 0) {
      final jobIndex = jobController.getJob(fd.id);
      if (jobIndex == -1) return;
      final job = jobController.jobTable[jobIndex];
      job.totalSize = fd.entries.fold<int>(0, (n, entry) => n + entry.size);
      job.fileCount = fd.entries.length;
      jobController.jobTable.refresh();
    } else if (options.value.home.isEmpty &&
        fileFetcher.isLikelyRemoteHomeResponse(fd.path)) {
      options.value.home = fd.path;
      if (_directoryRequestGeneration == 0) {
        _format(fd);
        directory.value = fd;
      }
    }
  }

  Future<void> sendFiles(
      SelectedItems items, DirectoryData otherSideData) async {
    if (items.isLocal != isLocal) return;
    if (!isWeb && !otherSideData.canReceiveFiles) {
      showToast(translate('Choose folder'));
      return;
    }
    final current = fileFetcher.sessionGuard();
    final isDownload = !isLocal;
    final origin = options.value;
    final showHidden = origin.showHidden;
    final sourceWindows = origin.isWindows;
    final destination = otherSideData.directory.path;
    final targetWindows = otherSideData.options.isWindows;
    final copyEmptyDirs = !isWeb &&
        (isLocal ||
            versionCmp(rootState.target?.ffiModel.pi.version ?? '', '1.3.3') >=
                0);
    final jobs = <(Entry, JobProgress)>[];
    for (final entry in items.items) {
      if (entry.isDrive) continue;
      final job = jobController.addTransferJob(entry, isDownload);
      if (!DownloadPaths.validName(entry.name, windows: targetWindows)) {
        jobController.jobError({
          'id': '${job.id}',
          'file_num': '0',
          'err': 'Invalid file name',
        });
        continue;
      }
      jobs.add((entry, job));
    }
    jobController.registerTransferConflictBatch(jobs.map((job) => job.$2.id));

    Future<void> send(Entry source, JobProgress progress) async {
      final id = progress.id;
      final folder = copyEmptyDirs && source.isDirectory;
      final target = PathUtil.join(destination, source.name, targetWindows);
      final directories = folder ? Completer<bool>() : null;
      progress.pendingDirectories = directories?.future;

      bool active() =>
          current() &&
          progress.state == JobState.inProgress &&
          identical(progress.pendingDirectories, directories?.future) &&
          jobController.hasTransferConflictJob(id);
      try {
        await bind.sessionSendFiles(
            sessionId: sessionId,
            actId: id,
            path: source.path,
            to: target,
            fileNum: 0,
            includeHidden: showHidden,
            isRemote: isDownload,
            isDir: source.isDirectory);
        if (!folder || !active()) return;

        // Empty directories travel separately. Resolve against the original
        // selection even if either pane navigates while the tree is being read.
        final empty =
            await fileFetcher.readEmptyDirs(source.path, isLocal, showHidden);
        if (!active()) return;
        final paths = empty
            .map((dir) => DownloadPaths.mapDirectory(
                source.path, dir.path, target,
                sourceWindows: sourceWindows, targetWindows: targetWindows))
            .toList();
        if (isDownload) {
          for (final path in paths) {
            if (!active()) return;
            await DownloadPaths.ensureNoLinks(destination, path);
          }
        }
        // Bound outstanding acknowledgements without serializing a round trip per folder.
        const batchSize = 16;
        for (var i = 0; i < paths.length && active(); i += batchSize) {
          await Future.wait(paths
              .skip(i)
              .take(batchSize)
              .map((dir) => createDirWithRemote(dir, isLocal)));
        }
      } catch (err) {
        if (!active()) return;
        jobController.jobError({
          'id': '$id',
          'file_num': '0',
          'err': err is FormatException
              ? err.message
              : err is TimeoutException
                  ? 'Timeout'
                  : err.toString(),
        });
        if (err is FormatException) {
          await jobController.cancelJob(id);
        }
      } finally {
        if (directories != null) {
          directories.complete(active());
          if (identical(progress.pendingDirectories, directories.future)) {
            progress.pendingDirectories = null;
          }
        }
      }
    }

    await Future.wait(jobs.map((job) => send(job.$1, job.$2)));
  }

  bool _removeCheckboxRemember = false;

  Future<void> removeAction(SelectedItems items) async {
    _removeCheckboxRemember = false;
    if (items.isLocal != isLocal) {
      debugPrint("Failed to removeFile, wrong files");
      return;
    }
    final isWindows = options.value.isWindows;
    final current = fileFetcher.sessionGuard();
    int? previousJob;
    await Future.forEach(items.items.toList(), (Entry item) async {
      // Closing the running row stops this selection, including later folders.
      final previous = previousJob;
      if (!current() ||
          (previous != null && jobController.getJob(previous) < 0)) return;
      var title = "";
      late final List<Entry> entries;
      // A folder link is a single entry, never a recursive selection.
      final folder = item.isDirectory && !item.isFolderLink;
      if (item.isFile || item.isFolderLink) {
        title = translate("Are you sure you want to delete this file?");
        entries = [item];
      } else if (item.isDirectory) {
        dialogManager?.showLoading(translate("Waiting"));
        final FileDirectory fd;
        try {
          fd = await fileFetcher.fetchDirectoryRecursiveToRemove(
              JobController.jobID.next(), item.path, items.isLocal, true);
          if (!current()) return;
        } catch (e) {
          if (!current()) return;
          dialogManager?.dismissAll();
          final dm = dialogManager;
          if (dm != null) {
            msgBox(sessionId, 'custom-error-nook-nocancel-hasclose',
                translate("Error"), e.toString(), '', dm);
          } else {
            debugPrint("removeAction error msgbox failed: $e");
          }
          return;
        }
        if (fd.path.isEmpty) {
          fd.path = item.path;
        }
        fd.format(isWindows);
        dialogManager?.dismissAll();
        if (fd.entries.isEmpty) {
          final deleteJobId = jobController.addDeleteDirJob(item, !isLocal, 0);
          previousJob = deleteJobId;
          final confirm = await showRemoveDialog(
              translate(
                  "Are you sure you want to delete this empty directory?"),
              item.name,
              false);
          if (!current()) return;
          if (confirm == true) {
            await sendRemoveEmptyDir(item.path, deleteJobId);
          } else {
            jobController.updateJobStatus(deleteJobId,
                error: "cancel", state: JobState.done);
          }
          return;
        }
        entries = fd.entries;
      } else {
        entries = [];
      }
      int deleteJobId;
      if (folder) {
        deleteJobId =
            jobController.addDeleteDirJob(item, !isLocal, entries.length);
      } else {
        deleteJobId = jobController.addDeleteFileJob(item, !isLocal);
      }
      previousJob = deleteJobId;

      bool? remembered;
      var allRemoved = true;
      for (var i = 0; i < entries.length; i++) {
        final entry = entries[i];
        final confirmed = remembered ??
            await showRemoveDialog(
              folder
                  ? '${translate("Are you sure you want to delete the file of this directory?")}\n${i + 1} / ${entries.length}'
                  : title,
              entry.path,
              folder,
            );
        if (!current()) return;
        if (_removeCheckboxRemember) remembered = confirmed == true;
        if (confirmed != true) {
          allRemoved = false;
          final last = remembered == false || i == entries.length - 1;
          jobController.updateJobStatus(deleteJobId,
              file_num: i, error: "cancel", state: last ? JobState.done : null);
          if (last) break;
          continue;
        }
        final removed = await jobController.removeEntry(
            deleteJobId, i, () => sendRemoveFile(entry.path, i, deleteJobId));
        if (!removed || !current()) return;
      }
      if (folder) {
        if (allRemoved) {
          await sendRemoveEmptyDir(item.path, deleteJobId);
        } else {
          jobController.updateJobStatus(deleteJobId,
              error: "cancel", state: JobState.done);
        }
      }
    });
    if (current()) await refresh();
  }

  Future<bool?> showRemoveDialog(
      String title, String content, bool showCheckbox) async {
    return await dialogManager?.show<bool>(
        (setState, Function(bool v) close, context) {
      cancel() => close(false);
      submit() => close(true);
      return CustomAlertDialog(
        title: Row(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            const Icon(Icons.warning_rounded, color: Colors.red),
            Expanded(
              child: Text(title).paddingOnly(
                left: 10,
              ),
            ),
          ],
        ),
        contentBoxConstraints:
            BoxConstraints(minHeight: 100, minWidth: 400, maxWidth: 400),
        content: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(content),
            Text(
              translate("This is irreversible!"),
              style: const TextStyle(
                fontWeight: FontWeight.bold,
                color: Colors.red,
              ),
            ).paddingOnly(top: 20),
            showCheckbox
                ? CheckboxListTile(
                    contentPadding: const EdgeInsets.all(0),
                    dense: true,
                    controlAffinity: ListTileControlAffinity.leading,
                    title: Text(
                      translate("Do this for all conflicts"),
                    ),
                    value: _removeCheckboxRemember,
                    onChanged: (v) {
                      if (v == null) return;
                      setState(() => _removeCheckboxRemember = v);
                    },
                  )
                : const SizedBox.shrink()
          ],
        ),
        actions: [
          dialogButton(
            "Cancel",
            icon: Icon(Icons.close_rounded),
            onPressed: cancel,
            isOutline: true,
          ),
          dialogButton(
            "OK",
            icon: Icon(Icons.done_rounded),
            onPressed: submit,
          ),
        ],
        onSubmit: submit,
        onCancel: cancel,
      );
    }, useAnimation: false);
  }

  Future<void> sendRemoveFile(String path, int fileNum, int actId) {
    return bind.sessionRemoveFile(
        sessionId: sessionId,
        actId: actId,
        path: path,
        isRemote: !isLocal,
        fileNum: fileNum);
  }

  Future<void> sendRemoveEmptyDir(String path, int jobId) async {
    // Both the first child and its parent reply with file_num 0.
    final request = JobController.jobID.next();
    final current = fileFetcher.sessionGuard();
    final removed = await jobController.removeEntry(
        request,
        0,
        () => bind.sessionRemoveAllEmptyDirs(
            sessionId: sessionId,
            actId: request,
            path: path,
            isRemote: !isLocal),
        directoryJob: jobId);
    if (!removed || !current()) return;
    final paths = options.value.isWindows
        ? PathUtil.windowsContext
        : PathUtil.posixContext;
    history.removeWhere(
        (entry) => paths.equals(path, entry) || paths.isWithin(path, entry));
  }

  Future<void> createDirWithRemote(String path, bool isRemote) {
    return jobController.fileAction((id) => bind.sessionCreateDir(
        sessionId: sessionId, actId: id, path: path, isRemote: isRemote));
  }

  Future<void> showNameDialog({Entry? item}) async {
    final dialogs = dialogManager;
    if (dialogs == null) return;
    final sameSession = fileFetcher.sessionGuard();
    final connected = dialogs.sessionGuard(sameAttempt: true);
    bool current() => sameSession() && connected();
    final parent = directory.value.path;
    final windows = options.value.isWindows;
    if (!directoryData().canReceiveFiles) {
      showToast(translate('Choose folder'));
      return;
    }
    final initial = item?.name ?? '';
    var input = initial;
    String? error;
    final name = await dialogs.show<String>((setState, close, context) {
      void submit() {
        if (item != null && input == initial) {
          close();
          return;
        }
        if (!DownloadPaths.validName(input, windows: windows)) {
          setState(() => error = translate(item == null || item.isDirectory
              ? 'Invalid folder name'
              : 'Invalid file name'));
        } else if (directory.value.entries
            .any((entry) => entry.name == input)) {
          setState(() => error = translate('Already exists'));
        } else {
          close(input);
        }
      }

      return CustomAlertDialog(
        title: Text(translate(item == null ? 'Create Folder' : 'Rename')),
        content: TextFormField(
          initialValue: initial,
          autofocus: true,
          onChanged: (value) {
            input = value;
            if (error != null) setState(() => error = null);
          },
          decoration: InputDecoration(
            labelText:
                item == null ? translate('Please enter the folder name') : null,
            errorText: error,
          ),
        ).workaroundFreezeLinuxMint(),
        actions: [
          dialogButton('Cancel', onPressed: () => close(), isOutline: true),
          dialogButton('OK', onPressed: submit),
        ],
        onSubmit: submit,
        onCancel: () => close(),
      );
    });
    if (name == null || !current() || directory.value.path != parent) return;
    try {
      if (item == null) {
        await createDirWithRemote(
            PathUtil.join(parent, name, windows), !isLocal);
      } else {
        await jobController.fileAction((id) => bind.sessionRenameFile(
            sessionId: sessionId,
            actId: id,
            path: item.path,
            newName: name,
            isRemote: !isLocal));
      }
    } catch (err) {
      if (!current()) return;
      msgBox(sessionId, 'custom-nocancel', 'Error',
          err is TimeoutException ? 'Timeout' : err.toString(), '', dialogs);
    }
    if (current() && directory.value.path == parent) await refresh();
  }
}

const _kOneWayFileTransferError = 'one-way-file-transfer-tip';
const _kTransferListChanged = 'Transfer file list changed. Restart the transfer.';
const _kTransferSourceChanged =
    'Transfer source changed. Restart the transfer.';

class _TransferBatch {
  final jobs = <int>{};
  final int? webId;
  bool? overwrite;
  _TransferBatch(this.webId);
}

class JobController {
  static final JobID jobID = JobID();
  final jobTable = List<JobProgress>.empty(growable: true).obs;
  final _fileActions = <int, Completer<void>>{};
  final _removals =
      <int, ({int index, int? directoryJob, Completer<bool> result})>{}.obs;
  final _transferBatches = <int, _TransferBatch>{};
  final _webBatches = <int, _TransferBatch>{};
  final GetSessionID getSessionID;
  final GetDialogManager getDialogManager;
  SessionID get sessionId => getSessionID();
  OverlayDialogManager? get alogManager => getDialogManager();
  int _lastTimeShowMsgbox = 0;

  JobController(this.getSessionID, this.getDialogManager);

  int getJob(int id) {
    return jobTable.indexWhere((element) => element.id == id);
  }

  // Only a dispatched removal has a cancel target. Pending confirmations,
  // finished rows and unrelated uploads must not own the mobile cancel button.
  JobProgress? get pendingRemoval {
    for (final entry in _removals.entries) {
      final pending = entry.value;
      if (pending.result.isCompleted) continue;
      final row = getJob(pending.directoryJob ?? entry.key);
      if (row >= 0) return jobTable[row];
    }
    return null;
  }

  void registerTransferConflictBatch(Iterable<int> jobIds, {int? batchId}) {
    // The browser posts one event per file in a selection.
    final batch = batchId == null
        ? _TransferBatch(null)
        : _webBatches.putIfAbsent(batchId, () => _TransferBatch(batchId));
    for (final id in jobIds) {
      if (identical(_transferBatches[id], batch)) continue;
      unregisterTransferConflictJob(id);
      batch.jobs.add(id);
      _transferBatches[id] = batch;
    }
  }

  bool hasTransferConflictJob(int jobId) => _transferBatches.containsKey(jobId);

  void unregisterTransferConflictJob(int jobId) {
    final batch = _transferBatches.remove(jobId);
    if (batch == null) return;
    batch.jobs.remove(jobId);
    if (batch.jobs.isEmpty && batch.webId != null) {
      _webBatches.remove(batch.webId);
    }
  }

  JobProgress addTransferJob(Entry from, bool isRemoteToLocal) {
    final job = JobProgress()
      ..type = JobType.transfer
      ..fileName = from.name.isEmpty ? path.basename(from.path) : from.name
      ..jobName = from.path
      ..totalSize = from.size
      ..state = JobState.inProgress
      ..id = jobID.next()
      ..isRemoteToLocal = isRemoteToLocal;
    jobTable.add(job);
    return job;
  }

  int addDeleteFileJob(Entry file, bool isRemote) {
    final jobID = JobController.jobID.next();
    jobTable.add(JobProgress()
      ..type = JobType.deleteFile
      ..fileName = path.basename(file.path)
      ..jobName = file.path
      ..totalSize = file.size
      ..state = JobState.none
      ..id = jobID
      ..isRemoteToLocal = isRemote);
    return jobID;
  }

  int addDeleteDirJob(Entry file, bool isRemote, int fileCount) {
    final jobID = JobController.jobID.next();
    jobTable.add(JobProgress()
      ..type = JobType.deleteDir
      ..fileName = path.basename(file.path)
      ..jobName = file.path
      ..fileCount = fileCount
      ..totalSize = file.size
      ..state = JobState.none
      ..id = jobID
      ..isRemoteToLocal = isRemote);
    return jobID;
  }

  void tryUpdateJobProgress(Map<String, dynamic> evt) {
    try {
      int id = int.parse(evt['id']);
      final jobIndex = getJob(id);
      if (jobIndex != -1) {
        final job = jobTable[jobIndex];
        if (job.state != JobState.inProgress) return;
        job.fileNum = int.parse(evt['file_num']);
        job.speed = double.parse(evt['speed']);
        job.finishedSize = int.parse(evt['finished_size']);
        job.recvJobRes = true;
        jobTable.refresh();
      }
    } catch (e) {
      debugPrint("Invalid file progress event");
    }
  }

  Future<void> fileAction(Future<void> Function(int) dispatch) {
    final id = jobID.next();
    return _requestFileReply(_fileActions, id, () => dispatch(id));
  }

  // Directory deletion is sequential per job. An unrelated transfer or a
  // delayed reply for the previous item must not authorize the next removal.
  Future<bool> removeEntry(int id, int index, Future<void> Function() send,
      {int? directoryJob}) async {
    // A confirmation can outlive the row, including the separate request
    // that removes the parent directory after its last file.
    final ownerId = directoryJob ?? id;
    final row = getJob(ownerId);
    if (row < 0 || _removals.containsKey(id)) return false;
    final owner = jobTable[row];
    final result = Completer<bool>();
    _removals[id] = (index: index, directoryJob: directoryJob, result: result);
    try {
      final removed = await send()
          .then((_) => result.future)
          .timeout(const Duration(seconds: 5));
      // The reply can win the race with dismissal before this await resumes.
      return removed && jobTable.contains(owner);
    } catch (e) {
      if (!result.isCompleted && jobTable.contains(owner)) {
        updateJobStatus(ownerId,
            file_num: directoryJob == null ? index : null,
            error: e is TimeoutException ? "Timeout" : "Error");
      }
      return false;
    } finally {
      if (_removals[id]?.result == result) _removals.remove(id);
    }
  }

  Future<bool> jobDone(Map<String, dynamic> evt) async {
    final id = int.tryParse('${evt['id']}');
    if (id == null) return false;
    final operation = _fileActions.remove(id);
    if (operation != null) {
      operation.complete();
      return false;
    }
    final fileNum = int.tryParse('${evt['file_num']}');
    final pending = _removals[id];
    if (pending != null) {
      if (pending.index != fileNum || pending.result.isCompleted) return false;
      pending.result.complete(true);
      final directory = pending.directoryJob;
      if (directory != null) {
        updateJobStatus(directory, state: JobState.done);
        return false;
      }
    }
    final jobIndex = getJob(id);
    if (jobIndex == -1) {
      unregisterTransferConflictJob(id);
      return false;
    }
    final job = jobTable[jobIndex];
    if (job.type == JobType.transfer) {
      final directories = job.pendingDirectories;
      if (directories != null) {
        if (!await directories || !jobTable.contains(job)) return false;
      }
      if (job.state != JobState.inProgress) return false;
    }
    job.recvJobRes = true;
    if (job.type == JobType.deleteFile || job.type == JobType.deleteDir) {
      if (pending == null) return false;
      if (fileNum != null) job.fileNum = fileNum;
      if (job.type == JobType.deleteFile) job.state = JobState.done;
      jobTable.refresh();
      // The controller refreshes the folder once after the entire selection.
      return false;
    } else {
      if (fileNum != null) job.fileNum = fileNum;
      job.speed = 0;
      job.state = JobState.done;
    }
    jobTable.refresh();
    if (job.state == JobState.done || job.state == JobState.error) {
      unregisterTransferConflictJob(id);
    }
    return true;
  }

  void jobError(Map<String, dynamic> evt) {
    final err = evt['err'].toString();
    final request = int.tryParse(evt['id']?.toString() ?? '');
    if (request == null) {
      debugPrint("Ignoring a file error with an invalid ID");
      return;
    }
    final operation = _fileActions.remove(request);
    if (operation != null) {
      operation.completeError(err);
      return;
    }
    final pending = _removals[request];
    final id = pending?.directoryJob ?? request;
    final index = int.tryParse('${evt['file_num']}');
    if (pending != null) {
      if (index != null && index >= 0 && index != pending.index) return;
      if (!pending.result.isCompleted) pending.result.complete(false);
    }
    final jobIndex = getJob(id);
    if (jobIndex != -1) {
      final job = jobTable[jobIndex];
      if (job.state == JobState.done && job.err == "cancel") return;
      if (job.needsTransferRestart) return;
      job.state = JobState.error;
      job.err = err;
      job.recvJobRes = true;
      if (job.type == JobType.transfer) {
        final fileNum = index;
        if (fileNum != null) job.fileNum = fileNum;
        if (err == "skipped") {
          job.state = JobState.done;
          job.finishedSize = job.totalSize;
        }
      } else if (job.type == JobType.deleteDir &&
          index != null &&
          pending?.directoryJob == null) {
        job.fileNum = index;
      }
      jobTable.refresh();
      if (job.state == JobState.done || job.state == JobState.error) {
        unregisterTransferConflictJob(job.id);
      }
    } else {
      unregisterTransferConflictJob(id);
    }
    if (err == _kOneWayFileTransferError) {
      if (DateTime.now().millisecondsSinceEpoch - _lastTimeShowMsgbox > 3000) {
        final dm = alogManager;
        if (dm != null) {
          _lastTimeShowMsgbox = DateTime.now().millisecondsSinceEpoch;
          msgBox(sessionId, 'custom-nocancel', 'Error', err, '', dm);
        }
      }
    }
  }

  void updateJobStatus(int id,
      {int? file_num, String? error, JobState? state}) {
    final jobIndex = getJob(id);
    if (jobIndex < 0) return;
    final job = jobTable[jobIndex];
    job.recvJobRes = true;
    if (file_num != null) {
      job.fileNum = file_num;
    }
    if (error != null) {
      job.err = error;
      job.state = JobState.error;
    }
    if (state != null) {
      job.state = state;
    }
    if (job.type == JobType.deleteFile && error == null) {
      job.state = JobState.done;
    }
    jobTable.refresh();
  }

  Future<void> cancelJob(int id) async {
    unregisterTransferConflictJob(id);
    await bind.sessionCancelJob(sessionId: sessionId, actId: id);
  }

  void dismissJob(JobProgress job) {
    if (!jobTable.remove(job)) return;
    if (job.type == JobType.deleteDir || job.type == JobType.deleteFile) {
      // A submitted removal cannot be undone. Stop the sequence here
      // without waiting for its reply or cancelling an unrelated transfer.
      for (final entry in _removals.entries) {
        final pending = entry.value;
        if ((pending.directoryJob ?? entry.key) == job.id &&
            !pending.result.isCompleted) {
          pending.result.complete(false);
        }
      }
      return;
    }
    if (job.state == JobState.paused || job.state == JobState.inProgress) {
      unawaited(cancelJob(job.id));
    }
  }

  Future<void> cancelTransferConflictBatch(int jobId) async {
    final jobIdsToCancel = _transferBatches[jobId]?.jobs.toSet() ?? {jobId};
    for (final id in jobIdsToCancel) {
      unregisterTransferConflictJob(id);
    }
    for (final job in jobTable) {
      if (!jobIdsToCancel.contains(job.id) || job.state == JobState.done) {
        continue;
      }
      job.state = JobState.done;
      job.err = "cancel";
      job.recvJobRes = true;
    }
    jobTable.refresh();
    final session = sessionId;
    for (final id in jobIdsToCancel) {
      if (session != sessionId) return;
      try {
        await bind.sessionCancelJob(sessionId: session, actId: id);
      } catch (e) {
        debugPrint('Could not cancel transfer $id.');
      }
    }
  }

  Future<void> loadLastJob(Map<String, dynamic> evt) async {
    final data = jsonDecode(evt['value']) as Map<String, dynamic>;
    final String remote = data['remote'];
    final String to = data['to'];
    final bool isRemote = data['is_remote'];
    final String source = isRemote ? remote : to;
    final int fileNum = data['file_num'];
    final bool showHidden = data['show_hidden'];
    final id = data['id'];
    final index = data.containsKey('auto_start') && id is int ? getJob(id) : -1;
    final previous = index < 0 ? null : jobTable[index];
    if (previous != null &&
        (previous.type != JobType.transfer ||
            previous.isRemoteToLocal != isRemote ||
            previous.jobName != source ||
            previous.state == JobState.done ||
            previous.state == JobState.error)) {
      return;
    }

    final start = data['auto_start'] == true && previous != null;
    final job = previous ?? (JobProgress()..id = jobID.next());
    if (!isRemote) job.finishedSize = 0;
    job
      ..type = JobType.transfer
      ..fileName = path.basename(source)
      ..jobName = source
      ..isRemoteToLocal = isRemote
      ..fileNum = fileNum
      ..remote = remote
      ..to = to
      ..showHidden = showHidden
      ..speed = 0
      ..recvJobRes = false
      ..pendingDirectories = null
      ..state = JobState.paused;
    if (previous == null) {
      jobTable.add(job);
    } else {
      jobTable.refresh();
    }
    registerTransferConflictBatch([job.id]);
    try {
      await bind.sessionAddJob(
        sessionId: sessionId,
        isRemote: isRemote,
        includeHidden: showHidden,
        actId: job.id,
        path: source,
        to: isRemote ? to : remote,
        fileNum: fileNum,
      );
      if (start && jobTable.contains(job)) await resumeJob(job.id);
    } catch (_) {
      updateJobStatus(job.id, error: "Error");
      unregisterTransferConflictJob(job.id);
    }
  }

  Future<void> resumeJob(int jobId) async {
    final index = getJob(jobId);
    if (index == -1) return;
    final job = jobTable[index];
    if (job.state != JobState.paused) return;
    job.state = JobState.inProgress;
    jobTable.refresh();
    try {
      await bind.sessionResumeJob(
          sessionId: sessionId, actId: job.id, isRemote: job.isRemoteToLocal);
    } catch (_) {
      if (job.state == JobState.inProgress) {
        job.state = JobState.paused;
        jobTable.refresh();
      }
    }
  }

  void updateFolderFiles(Map<String, dynamic> evt) {
    // ret: "{\"id\":1,\"num_entries\":12,\"total_size\":1264822.0}"
    Map<String, dynamic> info = json.decode(evt['info']);
    int id = info['id'];
    int num_entries = info['num_entries'];
    double total_size = info['total_size'];
    final jobIndex = getJob(id);
    if (jobIndex != -1) {
      final job = jobTable[jobIndex];
      job.fileCount = num_entries;
      job.totalSize = total_size.toInt();
      jobTable.refresh();
    }
  }

  void clear() {
    jobTable.clear();
    _transferBatches.clear();
    _webBatches.clear();
    cancelFileActions();
  }

  void cancelFileActions() {
    for (final action in _fileActions.values) {
      action.completeError(StateError(_kRemoteSessionChangedError));
    }
    _fileActions.clear();
    for (final entry in _removals.entries) {
      final pending = entry.value;
      if (pending.result.isCompleted) continue;
      pending.result.complete(false);
      updateJobStatus(pending.directoryJob ?? entry.key,
          error: "Connection closed");
    }
    _removals.clear();
  }
}

class _RemoteReadTask {
  final bool includeHidden;
  final Completer<FileDirectory> completer = Completer<FileDirectory>();
  final Completer<void> released = Completer<void>();
  late final Timer timer;

  _RemoteReadTask(this.includeHidden);
}

class FileFetcher {
  final Map<String, _RemoteReadTask> _remoteReadTasks = {};
  final remoteEmptyDirsTasks = <String, Completer<List<FileDirectory>>>{};
  final readRecursiveTasks = <int, Completer<FileDirectory>>{};
  int _remoteSessionGeneration = 0;

  final GetSessionID getSessionID;
  final ReadRemoteDirectory _readRemoteDirectory;
  SessionID get sessionId => getSessionID();

  FileFetcher(this.getSessionID, {ReadRemoteDirectory? readRemoteDirectory})
      : _readRemoteDirectory = readRemoteDirectory ??
            ((sessionId, path, includeHidden) => bind.sessionReadRemoteDir(
                sessionId: sessionId,
                path: path,
                includeHidden: includeHidden));

  bool hasPendingRemoteRead(String path) => _remoteReadTasks.containsKey(path);

  bool isLikelyRemoteHomeResponse(String path) =>
      _remoteReadTasks.isEmpty ||
      (_remoteReadTasks.length == 1 &&
          hasPendingRemoteRead("") &&
          !hasPendingRemoteRead(path));

  bool Function() sessionGuard() {
    final generation = _remoteSessionGeneration;
    return () => generation == _remoteSessionGeneration;
  }

  void beginRemoteSession() {
    _remoteSessionGeneration++;
    final pendingTasks = _remoteReadTasks.entries.toList(growable: false);
    for (final entry in pendingTasks) {
      final task = entry.value;
      if (!_removeRemoteReadTask(entry.key, task)) continue;
      task.completer.completeError(StateError(_kRemoteSessionChangedError));
    }
    for (final task in [
      ...remoteEmptyDirsTasks.values,
      ...readRecursiveTasks.values
    ]) {
      task.completeError(StateError(_kRemoteSessionChangedError));
    }
    remoteEmptyDirsTasks.clear();
    readRecursiveTasks.clear();
  }

  _RemoteReadTask _registerRemoteReadTask(String path, bool includeHidden) {
    if (hasPendingRemoteRead(path)) {
      throw "Failed to registerReadTask, already have same read job";
    }
    final task = _RemoteReadTask(includeHidden);
    _remoteReadTasks[path] = task;
    task.timer = Timer(_kRemoteReadDirTimeout, () {
      if (!_removeRemoteReadTask(path, task)) return;
      task.completer
          .completeError(TimeoutException('Folder request timed out'));
    });
    return task;
  }

  bool _removeRemoteReadTask(String path, _RemoteReadTask task) {
    if (!identical(_remoteReadTasks[path], task)) return false;
    _remoteReadTasks.remove(path);
    task.timer.cancel();
    task.released.complete();
    return true;
  }

  bool _completeRemoteReadTask(String path, FileDirectory directory) {
    final task = _remoteReadTasks[path];
    if (task == null || !_removeRemoteReadTask(path, task)) return false;
    task.completer.complete(directory);
    return true;
  }

  tryCompleteEmptyDirsTask(String? msg, String? isLocalStr) {
    if (msg == null || isLocalStr == null) return;
    try {
      final map = jsonDecode(msg);
      final String path = map["path"];
      if (map["error"] is String) {
        remoteEmptyDirsTasks.remove(path)?.completeError(map["error"]);
        return;
      }
      final List<dynamic> fdJsons = map["empty_dirs"];
      final List<FileDirectory> fds =
          fdJsons.map((fdJson) => FileDirectory.fromJson(fdJson)).toList();

      final completer = remoteEmptyDirsTasks.remove(path);

      completer?.complete(fds);
    } catch (e) {
      debugPrint("tryCompleteJob err: $e");
    }
  }

  void tryCompleteTask(String? msg, String? isLocalStr,
      {void Function(FileDirectory)? onRemote}) {
    if (msg == null || isLocalStr == null) return;
    try {
      final data = jsonDecode(msg);
      if (isLocalStr == 'false' && data['error'] is String) {
        tryCompleteRemoteTaskWithError(data['error'], path: data['path']);
        return;
      }
      final fd = FileDirectory.fromJson(data);
      if (isLocalStr == "false") onRemote?.call(fd);
      if (fd.id > 0) {
        final completer = readRecursiveTasks.remove(fd.id);
        completer?.complete(fd);
        return;
      }
      if (isLocalStr == "false" && fd.path.isNotEmpty) {
        if (_completeRemoteReadTask(fd.path, fd)) {
          return;
        }
        // A Home request uses an empty path but returns its resolved path.
        if (isLikelyRemoteHomeResponse(fd.path)) {
          _completeRemoteReadTask("", fd);
        }
      }
    } catch (e) {
      debugPrint("tryCompleteJob err: $e");
    }
  }

  bool tryCompleteRemoteTaskWithError(String error, {String? path}) {
    // Older peers send only id 0. Never guess between concurrent requests.
    if (path == null) {
      if (_remoteReadTasks.length != 1) return false;
      path = _remoteReadTasks.keys.single;
    }
    final task = _remoteReadTasks[path];
    if (task == null || !_removeRemoteReadTask(path, task)) return false;
    task.completer.completeError(error);
    return true;
  }

  // Complete a pending recursive read task with an error.
  // See FileModel.handleJobError() for why this is necessary.
  void tryCompleteRecursiveTaskWithError(int id, String error) {
    final completer = readRecursiveTasks.remove(id);
    if (completer != null && !completer.isCompleted) {
      completer.completeError(error);
    }
  }

  Future<List<FileDirectory>> readEmptyDirs(
      String path, bool isLocal, bool showHidden) async {
    if (isLocal) {
      final res = await bind.sessionReadLocalEmptyDirsRecursiveSync(
          sessionId: sessionId, path: path, includeHidden: showHidden);
      final data = jsonDecode(res);
      if (data is Map && data['error'] is String) {
        throw StateError(data['error']);
      }
      return (data as List)
          .map((item) => FileDirectory.fromJson(item))
          .toList();
    }
    return _requestFileReply(
        remoteEmptyDirsTasks,
        path,
        () => bind.sessionReadRemoteEmptyDirsRecursiveSync(
            sessionId: sessionId, path: path, includeHidden: showHidden));
  }

  Future<FileDirectory> fetchDirectory(
      String path, bool isLocal, bool showHidden) async {
    try {
      if (isLocal) {
        final res = await bind.sessionReadLocalDirSync(
            sessionId: sessionId, path: path, showHidden: showHidden);
        final data = jsonDecode(res);
        if (data['error'] is String) throw StateError(data['error']);
        return FileDirectory.fromJson(data);
      } else {
        final remoteSessionGeneration = _remoteSessionGeneration;
        final pendingTask = _remoteReadTasks[path];
        if (pendingTask != null) {
          if (pendingTask.includeHidden == showHidden) {
            return pendingTask.completer.future;
          }
          await pendingTask.released.future;
          if (remoteSessionGeneration != _remoteSessionGeneration) {
            throw StateError(_kRemoteSessionChangedError);
          }
          return fetchDirectory(path, isLocal, showHidden);
        }
        final task = _registerRemoteReadTask(path, showHidden);
        unawaited(Future<void>.sync(
                () => _readRemoteDirectory(sessionId, path, showHidden))
            .catchError((Object error, StackTrace stackTrace) {
          if (!_removeRemoteReadTask(path, task)) return;
          task.completer.completeError(error, stackTrace);
        }));
        return task.completer.future;
      }
    } catch (e) {
      return Future.error(e);
    }
  }

  Future<FileDirectory> fetchDirectoryRecursiveToRemove(
      int actID, String path, bool isLocal, bool showHidden) async {
    return _requestFileReply(
        readRecursiveTasks,
        actID,
        () => bind.sessionReadDirToRemoveRecursive(
            sessionId: sessionId,
            actId: actID,
            path: path,
            isRemote: !isLocal,
            showHidden: showHidden));
  }
}

class FileDirectory {
  List<Entry> entries = [];
  int id = 0;
  String path = "";

  FileDirectory();

  FileDirectory.fromJson(Map<String, dynamic> json) {
    id = json['id'];
    path = json['path'];
    json['entries'].forEach((v) {
      entries.add(Entry.fromJson(v));
    });
  }

  List<Entry> matchingEntries(String query) {
    if (query.isEmpty) return entries;
    final pattern = query.toLowerCase();
    return entries
        .where((entry) => entry.name.toLowerCase().contains(pattern))
        .toList(growable: false);
  }

  void format(bool isWindows, {SortBy? sort, bool? ascending}) {
    for (var entry in entries) {
      entry.path = PathUtil.join(path, entry.name, isWindows);
    }
    if (sort != null) {
      changeSortStyle(sort, ascending: ascending);
    }
  }

  void changeSortStyle(SortBy sort, {bool? ascending}) {
    entries = _sortList(entries, sort, ascending ?? sort.defaultAscending);
  }

  clear() {
    entries = [];
    id = 0;
    path = "";
  }
}

class Entry {
  int entryType = 4;
  int modifiedTime = 0;
  String name = "";
  String path = "";
  int size = 0;

  Entry();

  Entry.fromJson(Map<String, dynamic> json) {
    entryType = json['entry_type'];
    modifiedTime = json['modified_time'];
    name = json['name'];
    size = json['size'];
  }

  bool get isFile => entryType > 3;

  bool get isDirectory => entryType < 3;

  bool get isFolderLink => entryType == 2;

  bool get isDrive => entryType == 3;

  DateTime lastModified() {
    return DateTime.fromMillisecondsSinceEpoch(modifiedTime * 1000);
  }
}

enum JobState { none, inProgress, done, error, paused }

extension JobStateDisplay on JobState {
  String display() {
    switch (this) {
      case JobState.none:
        return translate("Waiting");
      case JobState.inProgress:
        return translate("Transfer file");
      case JobState.done:
        return translate("Finished");
      case JobState.error:
        return translate("Error");
      case JobState.paused:
        return translate("Waiting");
    }
  }
}

enum JobType { none, transfer, deleteFile, deleteDir }

class JobProgress {
  JobType type = JobType.none;
  JobState state = JobState.none;
  var recvJobRes = false;
  Future<bool>? pendingDirectories;
  var id = 0;
  var fileNum = 0;
  var speed = 0.0;
  var finishedSize = 0;
  var totalSize = 0;
  var fileCount = 0;
  // [isRemote == true] means [remote -> local]
  // var isRemote = false;
  // to-do use enum
  var isRemoteToLocal = false;
  var jobName = "";
  var fileName = "";
  var remote = "";
  var to = "";
  var showHidden = false;
  var err = "";
  int lastTransferredSize = 0;

  bool get needsTransferRestart =>
      type == JobType.transfer &&
      state == JobState.error &&
      (err == _kTransferListChanged || err == _kTransferSourceChanged);

  String get errorText => needsTransferRestart ? translate(err) : err;

  bool get _uploading =>
      !isWeb &&
      type == JobType.transfer &&
      !isRemoteToLocal &&
      state == JobState.inProgress;

  // Native progress uses zero-based indices until the batch end is sent.
  bool get waitingForReceiver =>
      _uploading && recvJobRes && fileNum == fileCount;

  String get sentSize => readableFileSize(finishedSize.toDouble());

  double get percent => totalSize > 0
      ? (finishedSize / totalSize).clamp(0.0, _uploading ? 0.99 : 1.0).toDouble()
      : 0;
  String get percentText => '${(percent * 100).toStringAsFixed(0)}%';

  clear() {
    type = JobType.none;
    state = JobState.none;
    recvJobRes = false;
    id = 0;
    fileNum = 0;
    speed = 0;
    finishedSize = 0;
    jobName = "";
    fileName = "";
    fileCount = 0;
    remote = "";
    to = "";
    err = "";
  }

  String display() {
    if (type == JobType.transfer) {
      if (waitingForReceiver) {
        return translate("Waiting for receiver confirmation");
      }
      if (state == JobState.done && err == "cancel") {
        return translate("Cancel");
      }
      if (state == JobState.done && err == "skipped") {
        return translate("Skipped");
      }
    } else if (type == JobType.deleteFile || type == JobType.deleteDir) {
      if (err == "cancel") {
        return translate("Cancel");
      }
    }

    return state.display();
  }

  String getStatus() {
    if (needsTransferRestart) return errorText;
    int handledFileCount = recvJobRes ? fileNum + 1 : fileNum;
    if (handledFileCount >= fileCount) {
      handledFileCount = fileCount;
    }
    if (state == JobState.done) {
      handledFileCount = fileCount;
      finishedSize = totalSize;
    }
    final filesStr = "$handledFileCount/$fileCount files";
    if (waitingForReceiver) return fileCount == 0 ? '' : "$filesStr, $sentSize";
    final sizeStr = totalSize > 0 ? readableFileSize(totalSize.toDouble()) : "";
    final sizePercentStr = totalSize > 0 && finishedSize > 0
        ? "${readableFileSize(finishedSize.toDouble())} / ${readableFileSize(totalSize.toDouble())}"
        : "";
    if (type == JobType.deleteFile) {
      return display();
    } else if (type == JobType.deleteDir) {
      var res = '';
      if (state == JobState.done || state == JobState.error) {
        res = display();
      }
      if (filesStr.isNotEmpty) {
        if (res.isNotEmpty) {
          res += " ";
        }
        res += filesStr;
      }

      if (sizeStr.isNotEmpty) {
        if (res.isNotEmpty) {
          res += ", ";
        }
        res += sizeStr;
      }
      return res;
    } else if (type == JobType.transfer) {
      var res = "";
      if (state != JobState.inProgress && state != JobState.none) {
        res += display();
      }
      if (filesStr.isNotEmpty) {
        if (res.isNotEmpty) {
          res += ", ";
        }
        res += filesStr;
      }
      if (sizeStr.isNotEmpty && state != JobState.inProgress) {
        if (res.isNotEmpty) {
          res += ", ";
        }
        res += sizeStr;
      }
      if (sizePercentStr.isNotEmpty && state == JobState.inProgress) {
        if (res.isNotEmpty) {
          res += ", ";
        }
        res += sizePercentStr;
      }
      return res;
    }
    return '';
  }
}

class PathUtil {
  static final windowsContext = path.Context(style: path.Style.windows);
  static final posixContext = path.Context(style: path.Style.posix);

  static String join(String path1, String path2, bool isWindows) {
    final pathUtil = isWindows ? windowsContext : posixContext;
    return pathUtil.join(path1, path2);
  }

  static List<String> split(String path, bool isWindows) {
    final pathUtil = isWindows ? windowsContext : posixContext;
    return pathUtil.split(path);
  }

  static String convert(String path, bool isMainWindows, bool isOtherWindows) {
    final mainPathUtil = isMainWindows ? windowsContext : posixContext;
    final otherPathUtil = isOtherWindows ? windowsContext : posixContext;
    return otherPathUtil.joinAll(mainPathUtil.split(path));
  }

  static String dirname(String path, bool isWindows) {
    final pathUtil = isWindows ? windowsContext : posixContext;
    return pathUtil.dirname(path);
  }
}

class DirectoryOptions {
  String home;
  bool showHidden;
  bool isWindows;

  DirectoryOptions(
      {this.home = "", this.showHidden = false, this.isWindows = false});

  clear() {
    home = "";
    showHidden = false;
    isWindows = false;
  }
}

class SelectedItems {
  final bool isLocal;
  final items = RxList<Entry>.empty(growable: true);

  SelectedItems({required this.isLocal});

  void add(Entry e) {
    if (e.isDrive) return;
    if (!items.contains(e)) {
      items.add(e);
    }
  }

  void remove(Entry e) {
    items.remove(e);
  }

  void clear() {
    items.clear();
  }

  void reconcile(List<Entry> entries) {
    if (items.isEmpty) return;
    final currentByPath = {for (final entry in entries) entry.path: entry};
    final reconciled = <Entry>[];
    for (final item in items) {
      final current = currentByPath[item.path];
      if (current != null && current.entryType == item.entryType) {
        reconciled.add(current);
      }
    }
    items
      ..clear()
      ..addAll(reconciled);
  }

  void selectAll(Iterable<Entry> entries) {
    items.assignAll(entries.where((entry) => !entry.isDrive));
  }

  static bool valid(RxList<Entry> items) {
    if (items.isNotEmpty) {
      // exclude DirDrive type
      return items.any((item) => !item.isDrive);
    }
    return false;
  }
}

// edited from [https://github.com/DevsOnFlutter/file_manager/blob/c1bf7f0225b15bcb86eba602c60acd5c4da90dd8/lib/file_manager.dart#L22]
List<Entry> _sortList(List<Entry> list, SortBy sort, bool ascending) {
  // Date order interleaves files and directories. Other modes group folders
  // and drives first. Compare raw metadata and compute text keys once per row.
  final rows = list.map((entry) {
    final name = entry.name.toLowerCase();
    final extension = sort == SortBy.type && entry.isFile
        ? name.substring(name.lastIndexOf('.') + 1)
        : '';
    return (entry: entry, name: name, extension: extension);
  }).toList(growable: false);
  rows.sort((a, b) {
    if (sort != SortBy.modified && a.entry.isFile != b.entry.isFile) {
      return a.entry.isFile ? 1 : -1;
    }
    final order = switch (sort) {
      SortBy.modified => a.entry.modifiedTime.compareTo(b.entry.modifiedTime),
      SortBy.size when a.entry.isFile => a.entry.size.compareTo(b.entry.size),
      SortBy.type => a.extension.compareTo(b.extension),
      _ => 0,
    };
    if (order != 0) return ascending ? order : -order;
    final name = a.name.compareTo(b.name);
    final tie = name != 0 ? name : a.entry.name.compareTo(b.entry.name);
    return ascending == sort.defaultAscending ? tie : -tie;
  });
  return rows.map((row) => row.entry).toList();
}
