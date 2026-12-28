import 'dart:async' show Timer;
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:provider/provider.dart' show Selector;
import 'package:flutter_gpu_texture_renderer/flutter_gpu_texture_renderer.dart';
import 'package:flutter_hbb/common/shared_state.dart';
import 'package:flutter_hbb/consts.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:get/get.dart';

import '../../common.dart';
import './platform_model.dart';

import 'package:texture_rgba_renderer/texture_rgba_renderer.dart'
    if (dart.library.html) 'package:flutter_hbb/web/texture_rgba_renderer.dart';

/// One allocation per display and renderer. A tab can disappear during either
/// plugin call. Finish that allocation before releasing it, never publish it
/// into a replacement view, and detach a live pointer before the first await.
class DisplayTexture {
  final void Function(int) _register;
  final Future<void> Function(int) _release;
  late Future<void> _ready;
  Future<void> get ready => _ready;
  Future<void> Function()? _retry;
  Timer? _retryTimer;
  bool _reportedError = false;
  Future<void>? _closing;
  int? _id;
  bool _attached = false;
  bool _closed = false;

  DisplayTexture({
    required Future<int?> Function() create,
    required Future<int?> Function(int) handle,
    required void Function(int) register,
    required void Function(int) publish,
    required Future<void> Function(int) release,
  })  : _register = register,
        _release = release {
    _ready = _open(create, handle, publish);
  }

  // Refreshes can arrive in bursts. Only an exhausted renderer may retry,
  // once per burst and only when a display update requests it.
  void _retryIfFailed() {
    final retry = _retry;
    if (retry == null || _closed) return;
    _retry = null;
    _retryTimer = Timer(const Duration(milliseconds: 500), () {
      _retryTimer = null;
      if (!_closed) _ready = retry();
    });
  }

  Future<void> _open(Future<int?> Function() create,
      Future<int?> Function(int) handle, void Function(int) publish,
      {int attempts = 2}) async {
    // A plugin can briefly be unavailable while a display is switching.
    // Release an incomplete allocation before reusing the texture key.
    for (var attempt = 0; attempt < attempts && !_closed; attempt++) {
      try {
        final id = await create();
        if (id != null && id >= 0) {
          _id = id;
          if (_closed) return;
          final ptr = await handle(id);
          if (_closed) return;
          if (ptr != null && ptr != 0) {
            _register(ptr);
            _attached = true;
            publish(id);
            return;
          }
        }
      } catch (error) {
        if (!_reportedError) {
          _reportedError = true;
          debugPrint('Failed to initialize display texture: $error');
        }
      }
      if (_closed || _attached) return;
      final failed = _id;
      if (failed != null) {
        _id = null;
        try {
          await _release(failed);
        } catch (error) {
          debugPrint('Failed to release incomplete display texture: $error');
          return;
        }
      }
      if (attempt + 1 < attempts && !_closed) {
        await Future<void>.delayed(const Duration(milliseconds: 100));
      }
    }
    if (!_closed) _retry = () => _open(create, handle, publish, attempts: 1);
  }

  Future<void> close(bool detach) => _closing ??= _close(detach);

  Future<void> _close(bool detach) async {
    _closed = true;
    _retryTimer?.cancel();
    _retry = null;
    try {
      // A tab transfer keeps the session and its new renderer alive.
      if (detach && _attached) {
        _register(0);
        await Future<void>.delayed(const Duration(milliseconds: 100));
      }
      await ready;
      final id = _id;
      if (id != null) await _release(id);
    } catch (error) {
      debugPrint('Failed to release display texture: $error');
    }
  }
}

class _Control {
  RxInt textureID = (-1).obs;

  int _rgbaTextureId = -1;
  int get rgbaTextureId => _rgbaTextureId;
  int _gpuTextureId = -1;
  int get gpuTextureId => _gpuTextureId;
  bool _isGpuTexture = false;
  bool get isGpuTexture => _isGpuTexture;

  setTextureType({bool gpuTexture = false}) {
    _isGpuTexture = gpuTexture;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }

  setRgbaTextureId(int id) {
    _rgbaTextureId = id;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }

  setGpuTextureId(int id) {
    _gpuTextureId = id;
    textureID.value = _isGpuTexture ? gpuTextureId : rgbaTextureId;
  }
}

class TextureModel {
  final WeakReference<FFI> parent;
  final Map<int, _Control> _control = {};
  final _textures = <int, List<DisplayTexture>>{};
  bool _transferring = false;

  TextureModel(this.parent);

  // A moved tab reuses its native session ID. Both views pause registration
  // until the source returns its cached state. Detach before that reply, but
  // let plugin cleanup finish independently of the new view.
  void beginWindowTransfer() {
    _transferring = true;
    onRemotePageDispose(true);
  }

  void finishWindowTransfer(int display) {
    _transferring = false;
    updateCurrentDisplay(display);
  }

  setTextureType({required int display, required bool gpuTexture}) {
    debugPrint("setTextureType: display=$display, isGpuTexture=$gpuTexture");
    ensureControl(display);
    _control[display]?.setTextureType(gpuTexture: gpuTexture);
    // For versions that do not support multiple displays, the display parameter is always 0, need set type of current display
    final ffi = parent.target;
    if (ffi == null) return;
    if (!ffi.ffiModel.pi.isSupportMultiDisplay) {
      final currentDisplay = CurrentDisplayState.find(ffi.id).value;
      if (currentDisplay != display) {
        debugPrint(
            "setTextureType: currentDisplay=$currentDisplay, isGpuTexture=$gpuTexture");
        ensureControl(currentDisplay);
        _control[currentDisplay]?.setTextureType(gpuTexture: gpuTexture);
      }
    }
  }

  RxInt getTextureId(int display) {
    ensureControl(display);
    return _control[display]!.textureID;
  }

  // In the multi-monitor software path, a new frame belongs to one tile.
  Widget watchDisplayFrame(int display, FilterQuality quality) {
    return Selector<ImageModel, (bool, ui.Image?)>(
      selector: (_, model) =>
          (model.softwareFrames.isEmpty, model.softwareFrames[display]),
      builder: (_, __, ___) => displayFrame(display, quality),
    );
  }

  Widget displayFrame(int display, FilterQuality quality) {
    final frames = parent.target?.imageModel.softwareFrames;
    if (frames != null && !frames.isEmpty) {
      return RawImage(
          image: frames[display], fit: BoxFit.fill, filterQuality: quality);
    }
    final textureId = getTextureId(display);
    return Obx(() =>
        Texture(textureId: textureId.value, filterQuality: quality));
  }

  @protected
  List<DisplayTexture> createTextures(FFI ffi, int display) {
    final session = ffi.sessionId;
    final key = bind.getNextTextureKey();
    final rgba = TextureRgbaRenderer();
    final textures = [
      DisplayTexture(
        create: () => rgba.createTexture(key),
        handle: (_) => rgba.getTexturePtr(key),
        register: (ptr) =>
            platformFFI.registerPixelbufferTexture(session, display, ptr),
        publish: (id) => _control[display]?.setRgbaTextureId(id),
        release: (_) async {
          await rgba.closeTexture(key);
        },
      ),
    ];
    if (bind.mainHasGpuTextureRender()) {
      final gpu = FlutterGpuTextureRenderer();
      textures.add(DisplayTexture(
        create: () => gpu.registerTexture(),
        handle: (id) => gpu.output(id),
        register: (ptr) => platformFFI.registerGpuTexture(session, display, ptr),
        publish: (id) => _control[display]?.setGpuTextureId(id),
        release: (id) async {
          await gpu.unregisterTexture(id);
        },
      ));
    }
    return textures;
  }

  void updateCurrentDisplay(int curDisplay) {
    if (_transferring) return;
    if (isWeb || (isWindows && !bind.mainSupportsExternalTextures())) return;
    final ffi = parent.target;
    if (ffi == null || ffi.closed) return;
    final all = curDisplay == kAllDisplayValue;
    final count = ffi.ffiModel.pi.displays.length;
    if (all && count == 0) return;
    for (var i = 0; i < (all ? count : 1); i++) {
      final display = all ? i : curDisplay;
      ensureControl(display);
      final textures =
          _textures.putIfAbsent(display, () => createTextures(ffi, display));
      for (final texture in textures) {
        texture._retryIfFailed();
      }
    }
    _textures.removeWhere((display, textures) {
      if (all ? display < count : display == curDisplay) return false;
      _control.remove(display);
      for (final texture in textures) {
        texture.close(true);
      }
      return true;
    });
  }

  Future<void> onRemotePageDispose(bool closeSession) async {
    final textures = _textures.values.expand((items) => items).toList();
    _textures.clear();
    _control.clear();
    await Future.wait(textures.map((texture) => texture.close(closeSession)));
  }

  Future<void> onViewCameraPageDispose(bool closeSession) =>
      onRemotePageDispose(closeSession);

  ensureControl(int display) {
    var ctl = _control[display];
    if (ctl == null) {
      ctl = _Control();
      _control[display] = ctl;
    }
  }
}
