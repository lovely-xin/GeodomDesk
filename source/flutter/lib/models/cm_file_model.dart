import 'dart:math' as math;
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/server_model.dart';
import 'package:get/get.dart';
import 'file_model.dart';

class CmFileModel {
  final WeakReference<FFI> parent;
  final _elapsed = Stopwatch()..start();

  CmFileModel(this.parent);

  Client? _client(int id) => parent.target?.serverModel.clients
      .firstWhereOrNull((client) => client.id == id);

  void onFileTransferLog(Map<String, dynamic> evt) {
    try {
      if (evt['transfer'] != null) {
        final data = jsonDecode(evt['transfer']);
        for (final item in data is List ? data : [data]) {
          _transfer(TransferJobSerdeData.fromJson(item));
        }
      } else if (evt['rename'] != null) {
        final data = FileRenameLog.fromJson(jsonDecode(evt['rename']));
        _action(data.connId, 0, '${data.path} → ${data.newName}',
            CmFileAction.rename);
      } else if (evt['remove'] != null || evt['create_dir'] != null) {
        final data = FileActionLog.fromJson(
            jsonDecode(evt['remove'] ?? evt['create_dir']));
        _action(
            data.connId,
            data.id,
            data.path,
            evt['remove'] != null
                ? CmFileAction.remove
                : CmFileAction.createDir,
            directory: data.dir);
      }
    } catch (e) {
      debugPrint('Invalid file transfer event: ${e.runtimeType}');
    }
  }

  void _transfer(TransferJobSerdeData data) {
    final client = _client(data.connId);
    if (client == null) return;
    final jobs = client.fileTransfers;
    final index =
        jobs.lastIndexWhere((job) => job.isTransfer() && job.id == data.id);
    final job = index < 0 ? CmFileLog() : jobs[index];
    job
      ..id = data.id
      ..action = data.isRemote
          ? CmFileAction.remoteToLocal
          : CmFileAction.localToRemote
      ..fileName = data.path
      ..totalSize = data.totalSize
      ..finishedSize = math.min(data.finishedSize, data.totalSize);

    if (data.cancel || data.error == 'skipped') {
      job.state = JobState.done;
      job.err = data.cancel ? 'cancel' : 'skipped';
    } else if (data.error.isNotEmpty) {
      job.state = JobState.error;
      job.err = data.error;
    } else if (data.done) {
      job.state = JobState.done;
    } else {
      // Bytes can reach 100% before the receiver commits the file.
      job.state = JobState.inProgress;
      final now = _elapsed.elapsedMilliseconds;
      final elapsed = now - job.lastSample;
      if (index < 0 || elapsed >= 1000) {
        if (index >= 0) {
          job.speed = math.max(0, data.transferred - job.lastTransferredSize) *
              1000 /
              elapsed;
        }
        job.lastTransferredSize = data.transferred;
        job.lastSample = now;
      }
    }
    if (index < 0) {
      jobs.add(job);
      _unread(client);
    } else {
      jobs.refresh();
    }
  }

  void _action(int connId, int id, String path, CmFileAction action,
      {bool directory = false}) {
    final client = _client(connId);
    if (client == null) return;
    final jobs = client.fileTransfers;
    final before = jobs.length;
    if (action == CmFileAction.remove && directory) {
      jobs.removeWhere((job) =>
          job.action == CmFileAction.remove &&
          (job.fileName.startsWith('$path/') ||
              job.fileName.startsWith('$path\\')));
    }
    final removed = before - jobs.length;
    jobs.add(CmFileLog()
      ..id = id
      ..fileName = path
      ..action = action
      ..state = JobState.done);
    _unread(client, removed);
  }

  void _unread(Client client, [int removed = 0]) {
    final owner = parent.target;
    if (owner == null ||
        (owner.chatModel.isShowCMSidePage &&
            owner.serverModel.isSelectedClient(client))) return;
    final count = client.unreadChatMessageCount;
    count.value =
        (count.value >= removed ? count.value - removed : count.value) + 1;
  }
}

enum CmFileAction {
  none,
  remoteToLocal,
  localToRemote,
  remove,
  createDir,
  rename,
}

class CmFileLog {
  JobState state = JobState.none;
  var id = 0;
  var speed = 0.0;
  var finishedSize = 0;
  var totalSize = 0;
  CmFileAction action = CmFileAction.none;
  var fileName = "";
  var err = "";
  int lastTransferredSize = 0;
  int lastSample = 0;

  String display() {
    if (state == JobState.done && err == "cancel") return translate("Cancel");
    if (state == JobState.done && err == "skipped") {
      return translate("Skipped");
    }
    return state.display();
  }

  bool isTransfer() {
    return action == CmFileAction.remoteToLocal ||
        action == CmFileAction.localToRemote;
  }
}

class TransferJobSerdeData {
  int connId;
  int id;
  String path;
  bool isRemote;
  int totalSize;
  int finishedSize;
  int transferred;
  bool done;
  bool cancel;
  String error;

  TransferJobSerdeData({
    required this.connId,
    required this.id,
    required this.path,
    required this.isRemote,
    required this.totalSize,
    required this.finishedSize,
    required this.transferred,
    required this.done,
    required this.cancel,
    required this.error,
  });

  TransferJobSerdeData.fromJson(dynamic d)
      : this(
          connId: d['connId'] ?? 0,
          id: int.tryParse(d['id'].toString()) ?? 0,
          path: d['dataSource'] ?? '',
          isRemote: d['isRemote'] ?? false,
          totalSize: d['totalSize'] ?? 0,
          finishedSize: d['finishedSize'] ?? 0,
          transferred: d['transferred'] ?? 0,
          done: d['done'] ?? false,
          cancel: d['cancel'] ?? false,
          error: d['error'] ?? '',
        );
}

class FileActionLog {
  int id = 0;
  int connId = 0;
  String path = '';
  bool dir = false;

  FileActionLog({
    required this.connId,
    required this.id,
    required this.path,
    required this.dir,
  });

  FileActionLog.fromJson(dynamic d)
      : this(
          connId: d['connId'] ?? 0,
          id: d['id'] ?? 0,
          path: d['path'] ?? '',
          dir: d['dir'] ?? false,
        );
}

class FileRenameLog {
  int connId = 0;
  String path = '';
  String newName = '';

  FileRenameLog({
    required this.connId,
    required this.path,
    required this.newName,
  });

  FileRenameLog.fromJson(dynamic d)
      : this(
          connId: d['connId'] ?? 0,
          path: d['path'] ?? '',
          newName: d['newName'] ?? '',
        );
}
