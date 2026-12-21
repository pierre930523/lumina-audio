part of '../ffi_audio_service.dart';

mixin _FfiLocalIpcMixin on _FfiAudioServiceBase
    implements LocalIpcHostService {
  _LuminaIpcSetRequestCbDart? _ipcSetRequestCbFn;
  _LuminaStrIntDart? _ipcServerStartFn;
  _LuminaVoidIntDart? _ipcServerStopFn;
  _LuminaIpcCompleteDart? _ipcCompleteRequestFn;
  _LuminaStrPtrDart? _ipcProbeLocalFilesFn;

  ffi.NativeCallable<_LuminaIpcRequestCbNative>? _ipcRequestCallable;
  final StreamController<LocalIpcIncomingRequest> _localIpcRequestController =
      StreamController<LocalIpcIncomingRequest>.broadcast();

  @override
  Stream<LocalIpcIncomingRequest> get localIpcRequestStream =>
      _localIpcRequestController.stream;

  void _onNativeLocalIpcRequest(int requestId, ffi.Pointer<ffi.Uint8> jsonPtr) {
    // Ownership contract: ALWAYS free jsonPtr via lumina_string_free inside
    // _takeRustString before any early return.
    String? rawJson;
    try {
      rawJson = _takeRustString(jsonPtr);
    } catch (_) {
      rawJson = null;
    }
    if (_disposed || rawJson == null) return;
    final req = LocalIpcIncomingRequest.tryParseJson(requestId, rawJson);
    if (req == null) {
      completeLocalIpcRequest(
        requestId,
        LocalIpcResponse.error(
          'unknown',
          code: 'invalid_request',
          error: 'Malformed IPC request payload',
        ),
      );
      return;
    }
    if (_localIpcRequestController.isClosed ||
        !_localIpcRequestController.hasListener) {
      completeLocalIpcRequest(
        requestId,
        LocalIpcResponse.error(
          req.commandType,
          code: 'ipc_not_ready',
          error: 'Main window IPC listener is not ready',
        ),
      );
      return;
    }
    _localIpcRequestController.add(req);
  }

  @override
  void _bindLocalIpcSymbols(ffi.DynamicLibrary dylib) {
    F? tryLookup<F>(F Function() lookup) {
      try {
        return lookup();
      } catch (_) {
        return null;
      }
    }

    _ipcSetRequestCbFn = tryLookup(
      () => dylib.lookupFunction<
        _LuminaIpcSetRequestCbNative,
        _LuminaIpcSetRequestCbDart
      >('lumina_ipc_set_request_callback'),
    );
    _ipcServerStartFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
        'lumina_ipc_server_start',
      ),
    );
    _ipcServerStopFn = tryLookup(
      () => dylib.lookupFunction<_LuminaVoidIntNative, _LuminaVoidIntDart>(
        'lumina_ipc_server_stop',
      ),
    );
    _ipcCompleteRequestFn = tryLookup(
      () => dylib.lookupFunction<
        _LuminaIpcCompleteNative,
        _LuminaIpcCompleteDart
      >('lumina_ipc_complete_request'),
    );
    _ipcProbeLocalFilesFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrPtrNative, _LuminaStrPtrDart>(
        'lumina_ipc_probe_local_files',
      ),
    );
  }

  @override
  bool startLocalIpcServer({String? socketNameOverride}) {
    if (_disposed || !isNativeBound) return false;
    final setCb = _ipcSetRequestCbFn;
    final startFn = _ipcServerStartFn;
    if (setCb == null || startFn == null) return false;

    if (_ipcRequestCallable == null) {
      try {
        final callable = ffi.NativeCallable<_LuminaIpcRequestCbNative>.listener(
          _onNativeLocalIpcRequest,
        );
        _ipcRequestCallable = callable;
        setCb(callable.nativeFunction);
      } catch (_) {
        _ipcRequestCallable?.close();
        _ipcRequestCallable = null;
        return false;
      }
    }

    try {
      final rc = (socketNameOverride == null || socketNameOverride.trim().isEmpty)
          ? startFn(ffi.nullptr)
          : _withNativeUtf8(socketNameOverride.trim(), startFn);
      return rc == 0;
    } catch (_) {
      return false;
    }
  }

  @override
  void stopLocalIpcServer() {
    if (isNativeBound) {
      try {
        _ipcSetRequestCbFn?.call(ffi.nullptr);
      } catch (_) {}
      try {
        _ipcServerStopFn?.call();
      } catch (_) {}
    }
    _ipcRequestCallable?.close();
    _ipcRequestCallable = null;
  }

  @override
  void completeLocalIpcRequest(int requestId, LocalIpcResponse response) {
    if (!isNativeBound) return;
    final fn = _ipcCompleteRequestFn;
    if (fn == null || requestId <= 0) return;
    try {
      final encoded = jsonEncode(response.toJson());
      _withNativeUtf8(encoded, (ptr) => fn(requestId, ptr));
    } catch (_) {}
  }

  @override
  List<Map<String, dynamic>> probeLocalAudioFiles(List<String> paths) {
    if (_disposed || !isNativeBound || paths.isEmpty) {
      return const <Map<String, dynamic>>[];
    }
    final fn = _ipcProbeLocalFilesFn;
    if (fn == null) return const <Map<String, dynamic>>[];
    try {
      final encoded = jsonEncode(paths);
      final raw = _withNativeUtf8(encoded, (ptr) => _takeRustString(fn(ptr)));
      if (raw == null || raw.trim().isEmpty) {
        return const <Map<String, dynamic>>[];
      }
      final decoded = jsonDecode(raw);
      if (decoded is! List) return const <Map<String, dynamic>>[];
      return decoded
          .whereType<Map>()
          .map((e) => Map<String, dynamic>.from(e))
          .toList(growable: false);
    } catch (_) {
      return const <Map<String, dynamic>>[];
    }
  }

  void _disposeLocalIpc() {
    stopLocalIpcServer();
    if (!_localIpcRequestController.isClosed) {
      unawaited(_localIpcRequestController.close());
    }
  }
}
