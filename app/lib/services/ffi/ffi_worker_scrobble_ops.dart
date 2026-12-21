part of '../ffi_audio_service.dart';

Map<String, _FfiWorkerOpHandler> _buildFfiScrobbleReadHandlers(
  _FfiWorkerNativeHelpers h,
) {
  final dylib = h.dylib;
  final getStatusFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaVoidPtrNative, _LuminaVoidPtrDart>(
      'lumina_scrobble_get_status',
    ),
  );
  final sponsorBlockFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaStrPtrNative, _LuminaStrPtrDart>(
      'lumina_ytm_sponsorblock_segments',
    ),
  );

  return <String, _FfiWorkerOpHandler>{
    'scrobble_get_status': (_) =>
        getStatusFn != null ? h.takeString(getStatusFn()) : null,
    'ytm_sponsorblock_segments': (args) {
      final payloadJson = args['payloadJson'] as String;
      return sponsorBlockFn != null
          ? h.takeString(h.withUtf8(payloadJson, sponsorBlockFn))
          : null;
    },
  };
}

Map<String, _FfiWorkerOpHandler> _buildFfiScrobbleWriteHandlers(
  _FfiWorkerNativeHelpers h,
) {
  final dylib = h.dylib;
  final configureFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaStrPtrNative, _LuminaStrPtrDart>(
      'lumina_scrobble_configure_service',
    ),
  );
  final setThresholdFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaIntToPtrNative, _LuminaIntToPtrDart>(
      'lumina_scrobble_set_threshold',
    ),
  );
  final nowPlayingFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaStrIntNative, _LuminaStrIntDart>(
      'lumina_scrobble_now_playing',
    ),
  );
  final submitFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaStrPtrNative, _LuminaStrPtrDart>(
      'lumina_scrobble_submit',
    ),
  );
  final flushFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaVoidPtrNative, _LuminaVoidPtrDart>(
      'lumina_scrobble_flush_backlog',
    ),
  );
  final lastErrorMsgFn = h.tryLookup(
    () => dylib.lookupFunction<_LuminaVoidPtrNative, _LuminaVoidPtrDart>(
      'lumina_last_error_message',
    ),
  );

  return <String, _FfiWorkerOpHandler>{
    'scrobble_configure_service': (args) {
      final payloadJson = args['payloadJson'] as String;
      final raw = configureFn != null
          ? h.takeString(h.withUtf8(payloadJson, configureFn))
          : null;
      final err = raw == null && lastErrorMsgFn != null
          ? h.takeString(lastErrorMsgFn())
          : null;
      return <String?>[raw, err];
    },
    'scrobble_set_threshold': (args) {
      final pct = (args['thresholdPercent'] as int?) ?? 50;
      return setThresholdFn != null ? h.takeString(setThresholdFn(pct)) : null;
    },
    'scrobble_now_playing': (args) {
      final payloadJson = args['payloadJson'] as String;
      return nowPlayingFn != null
          ? h.withUtf8(payloadJson, nowPlayingFn)
          : -1;
    },
    'scrobble_submit': (args) {
      final payloadJson = args['payloadJson'] as String;
      return submitFn != null ? h.takeString(h.withUtf8(payloadJson, submitFn)) : null;
    },
    'scrobble_flush_backlog': (_) =>
        flushFn != null ? h.takeString(flushFn()) : null,
  };
}
