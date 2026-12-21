part of '../ffi_audio_service.dart';

mixin _FfiMediaControlsMixin on _FfiAudioServiceBase {
  _LuminaVoidIntDart? _mediaControlsInitFn;
  _LuminaIntToIntDart? _mediaControlsSetEnabledFn;
  _LuminaMediaSetEventCbDart? _mediaControlsSetEventCbFn;
  _LuminaStrIntDart? _mediaControlsUpdateMetadataFn;
  _LuminaStrIntDart? _mediaControlsUpdatePlaybackFn;
  _LuminaVoidIntDart? _mediaControlsShutdownFn;
  _LuminaStrIntDart? _discordRpcSetConfigFn;
  _LuminaStrIntDart? _discordRpcUpdateFn;
  _LuminaVoidIntDart? _discordRpcShutdownFn;

  ffi.NativeCallable<_LuminaMediaEventCbNative>? _mediaEventCallable;
  final StreamController<SystemMediaControlEvent> _mediaEventController =
      StreamController<SystemMediaControlEvent>.broadcast();

  @override
  Stream<SystemMediaControlEvent> get systemMediaEventStream =>
      _mediaEventController.stream;

  void _onNativeMediaControlEvent(ffi.Pointer<ffi.Uint8> jsonPtr) {
    // Ownership contract: ALWAYS free jsonPtr via lumina_string_free inside
    // _takeRustString before any early return.
    String? rawJson;
    try {
      rawJson = _takeRustString(jsonPtr);
    } catch (_) {
      rawJson = null;
    }
    if (_disposed || rawJson == null || rawJson.trim().isEmpty) return;
    final ev = SystemMediaControlEvent.tryParseJson(rawJson);
    if (ev != null && !_mediaEventController.isClosed) {
      _mediaEventController.add(ev);
    }
  }

  @override
  void _bindMediaControlsSymbols(
    ffi.DynamicLibrary dylib, {
    required bool headless,
  }) {
    F? tryLookup<F>(F Function() lookup) {
      try {
        return lookup();
      } catch (_) {
        return null;
      }
    }

    _mediaControlsInitFn = tryLookup(
      () => dylib.lookupFunction<_LuminaVoidIntNative, _LuminaVoidIntDart>(
        'lumina_media_controls_init',
      ),
    );
    _mediaControlsSetEnabledFn = tryLookup(
      () => dylib.lookupFunction<_LuminaIntToIntNative, _LuminaIntToIntDart>(
        'lumina_media_controls_set_enabled',
      ),
    );
    _mediaControlsSetEventCbFn = tryLookup(
      () => dylib.lookupFunction<
        _LuminaMediaSetEventCbNative,
        _LuminaMediaSetEventCbDart
      >('lumina_media_controls_set_event_callback'),
    );
    _mediaControlsUpdateMetadataFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
        'lumina_media_controls_update_metadata',
      ),
    );
    _mediaControlsUpdatePlaybackFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
        'lumina_media_controls_update_playback',
      ),
    );
    _mediaControlsShutdownFn = tryLookup(
      () => dylib.lookupFunction<_LuminaVoidIntNative, _LuminaVoidIntDart>(
        'lumina_media_controls_shutdown',
      ),
    );
    _discordRpcSetConfigFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
        'lumina_discord_rpc_set_config',
      ),
    );
    _discordRpcUpdateFn = tryLookup(
      () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
        'lumina_discord_rpc_update',
      ),
    );
    _discordRpcShutdownFn = tryLookup(
      () => dylib.lookupFunction<_LuminaVoidIntNative, _LuminaVoidIntDart>(
        'lumina_discord_rpc_shutdown',
      ),
    );

    if (headless || _disposed) return;

    final setCb = _mediaControlsSetEventCbFn;
    if (setCb != null) {
      try {
        final callable = ffi.NativeCallable<_LuminaMediaEventCbNative>.listener(
          _onNativeMediaControlEvent,
        );
        _mediaEventCallable = callable;
        setCb(callable.nativeFunction);
      } catch (_) {
        _mediaEventCallable?.close();
        _mediaEventCallable = null;
      }
    }

    try {
      _mediaControlsInitFn?.call();
    } catch (_) {}
  }

  @override
  void setSystemMediaControlsEnabled(bool enabled) {
    if (_disposed || !isNativeBound) return;
    try {
      _mediaControlsSetEnabledFn?.call(enabled ? 1 : 0);
    } catch (_) {}
  }

  @override
  void updateNativeMediaMetadata(Map<String, dynamic> payload) {
    if (_disposed || !isNativeBound) return;
    final fn = _mediaControlsUpdateMetadataFn;
    if (fn == null) return;
    try {
      final encoded = jsonEncode(payload);
      _withNativeUtf8(encoded, (ptr) => fn(ptr));
    } catch (_) {}
  }

  @override
  void updateNativeMediaPlayback(Map<String, dynamic> payload) {
    if (_disposed || !isNativeBound) return;
    final fn = _mediaControlsUpdatePlaybackFn;
    if (fn == null) return;
    try {
      final encoded = jsonEncode(payload);
      _withNativeUtf8(encoded, (ptr) => fn(ptr));
    } catch (_) {}
  }

  @override
  void setDiscordRpcConfig({
    required bool enabled,
    required bool showPlatformSource,
    String? clientId,
  }) {
    if (_disposed || !isNativeBound) return;
    final fn = _discordRpcSetConfigFn;
    if (fn == null) return;
    try {
      final encoded = jsonEncode(<String, dynamic>{
        'enabled': enabled,
        'show_platform_source': showPlatformSource,
        if (clientId != null && clientId.trim().isNotEmpty)
          'client_id': clientId.trim(),
      });
      _withNativeUtf8(encoded, (ptr) => fn(ptr));
    } catch (_) {}
  }

  @override
  void updateDiscordRpcPresence(Map<String, dynamic> payload) {
    if (_disposed || !isNativeBound) return;
    final fn = _discordRpcUpdateFn;
    if (fn == null) return;
    try {
      final encoded = jsonEncode(payload);
      _withNativeUtf8(encoded, (ptr) => fn(ptr));
    } catch (_) {}
  }

  @override
  void shutdownDiscordRpc() {
    if (!isNativeBound) return;
    try {
      _discordRpcShutdownFn?.call();
    } catch (_) {}
  }

  void _disposeMediaControls() {
    if (isNativeBound) {
      try {
        _mediaControlsSetEventCbFn?.call(ffi.nullptr);
      } catch (_) {}
      try {
        _mediaControlsShutdownFn?.call();
      } catch (_) {}
      shutdownDiscordRpc();
    }
    _mediaEventCallable?.close();
    _mediaEventCallable = null;
    if (!_mediaEventController.isClosed) {
      unawaited(_mediaEventController.close());
    }
  }
}
