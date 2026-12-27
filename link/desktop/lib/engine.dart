import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';
import 'package:ffi/ffi.dart';

typedef Data = Map<String, dynamic>;
typedef Dispatch = Future<Data> Function(Data);
typedef _Exchange = Pointer<Utf8> Function(Pointer<Utf8>, IntPtr);
typedef _Dispose = Void Function(Pointer<Utf8>);

class Engine {
  final ReceivePort _output = ReceivePort();
  final _ready = Completer<SendPort?>();
  final _closed = Completer<void>();
  final Map<int, Completer<Data>> _calls = {};
  int _next = 0;
  bool _closing = false;
  String? _fatal;
  Engine() {
    _output.listen((v) {
      if (v is SendPort) {
        _ready.complete(v);
      } else if (v == null || v is String) {
        _fatal = v as String? ?? '连接核心已退出';
        final failed = <String, dynamic>{'ok': false, 'error': _fatal};
        if (!_ready.isCompleted) _ready.complete(null);
        for (final call in _calls.values) {
          call.complete(failed);
        }
        _calls.clear();
        _closing = true;
        if (!_closed.isCompleted) _closed.complete();
        _output.close();
      } else {
        _calls.remove(v[0])?.complete(v[1] as Data);
      }
    });
    Isolate.spawn(_worker, _output.sendPort, onExit: _output.sendPort)
        .catchError((Object e) {
      _output.sendPort.send('连接核心未能启动');
      return Isolate.current;
    });
  }

  Future<Data> send(Data body) async {
    if (_closing) return {'ok': false, 'error': _fatal ?? '连接核心已退出'};
    try {
      final port = await _ready.future;
      if (_closing || port == null)
        return {'ok': false, 'error': _fatal ?? '程序正在退出'};
      if (body['op'] == 'native_list' || body['op'] == 'native_close') {
        // These are local GeodomDesk subprocess calls, never ordered with
        // Link's UI queue. A slow listing must not delay an approval.
        try {
          return await _external(body);
        } catch (_) {
          return {'ok': false, 'error': '未能核对 GeodomDesk 映射，请刷新列表'};
        }
      }
      final id = ++_next;
      final result = _calls[id] = Completer<Data>();
      port.send([id, body]);
      return await result.future;
    } catch (_) {
      return {'ok': false, 'error': '无法加载原生核心，请解压完整的 GeodomLink 包'};
    }
  }

  Future<void> stop() async {
    if (!_closing) {
      _closing = true;
      try {
        (await _ready.future.timeout(const Duration(seconds: 2)))?.send(null);
      } catch (_) {}
    }
    await _closed.future.timeout(const Duration(seconds: 3), onTimeout: () {});
  }

  static Future<Data> _external(Data request) =>
      Isolate.run(() => _Api().invoke(request));

  static void _worker(SendPort owner) {
    try {
      final api = _Api();
      final input = ReceivePort();
      owner.send(input.sendPort);
      input.listen((message) {
        if (message == null) {
          api.stop();
          input.close();
        } else {
          owner.send([message[0], api.invoke(message[1] as Data)]);
        }
      });
    } catch (_) {
      owner.send('无法加载原生核心，请解压完整的 GeodomLink 包');
    }
  }
}

class _Api {
  final lib = DynamicLibrary.open(File(Platform.resolvedExecutable)
      .parent
      .uri
      .resolve(Platform.isWindows ? 'geodomlink.dll' : 'lib/libgeodomlink.so')
      .toFilePath());
  late final call =
      lib.lookupFunction<_Exchange, Pointer<Utf8> Function(Pointer<Utf8>, int)>(
          'geodom_link_call');
  late final release =
      lib.lookupFunction<_Dispose, void Function(Pointer<Utf8>)>(
          'geodom_link_free');
  late final stop =
      lib.lookupFunction<Void Function(), void Function()>('geodom_link_stop');
  Data invoke(Data request) {
    final serialized = jsonEncode(request).toNativeUtf8();
    Pointer<Utf8> response = nullptr;
    try {
      response = call(serialized, serialized.length);
      if (response == nullptr) throw StateError('empty');
      return jsonDecode(response.toDartString()) as Data;
    } catch (_) {
      return {'ok': false, 'error': '无法读取本机响应，请确认已完整解压'};
    } finally {
      if (response != nullptr) release(response);
      malloc.free(serialized);
    }
  }
}
