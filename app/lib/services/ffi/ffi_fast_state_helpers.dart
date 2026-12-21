part of '../ffi_audio_service.dart';

extension _FfiFastStateExt on _FfiAudioServiceBase {
  ffi.Pointer<LuminaPlaybackFastStateStruct>? _ensureFastStateBuf() {
    if (_fastStateBuf != null) return _fastStateBuf;
    final alloc = _bytesAllocFn;
    if (alloc == null) return null;
    final size = ffi.sizeOf<LuminaPlaybackFastStateStruct>();
    _fastStateBuf = alloc(size).cast<LuminaPlaybackFastStateStruct>();
    return _fastStateBuf;
  }

  void _disposeFastStateBuf() {
    final buf = _fastStateBuf;
    _fastStateBuf = null;
    if (buf != null && _bytesFreeFn != null) {
      _bytesFreeFn!(
        buf.cast<ffi.Uint8>(),
        ffi.sizeOf<LuminaPlaybackFastStateStruct>(),
      );
    }
  }

  bool _applyFastStateSnapshot({
    required int stateCode,
    required int posMs,
    required int durMs,
    required int playbackEpoch,
    required int seekEpoch,
    required int swapGen,
    required int playReqId,
    required int loadedReqId,
    required bool isSeeking,
    required bool deviceLost,
    required bool hasError,
    required bool standbyReady,
    bool Function()? fullJsonFetcher,
  }) {
    if (_activeEpoch > 0 && playbackEpoch < _activeEpoch) return false;
    if (_activeRequestId > 0 && playReqId > 0 && playReqId != _activeRequestId) {
      return false;
    }
    var status = PlaybackStatus.fromCode(stateCode);
    if (_activeRequestId > 0 && playReqId > loadedReqId) {
      status = PlaybackStatus.loading;
    }
    final needsFullJson =
        status != _state.status ||
        playbackEpoch != _state.playbackEpoch ||
        swapGen != _lastObservedSwapGeneration ||
        hasError ||
        status == PlaybackStatus.error ||
        standbyReady != _lastFastStandbyReady ||
        _state.track == null;
    if (needsFullJson && fullJsonFetcher != null) {
      return fullJsonFetcher();
    }
    if (status == PlaybackStatus.stopped ||
        status == PlaybackStatus.error ||
        status == PlaybackStatus.paused) {
      if (_isReroutingDevice) return false;
      _positionTimer?.cancel();
    }
    final currentTrack = _state.track;
    final updatedTrack =
        currentTrack != null &&
            durMs > 0 &&
            currentTrack.duration.inMilliseconds != durMs
        ? currentTrack.copyWith(duration: Duration(milliseconds: durMs))
        : currentTrack;
    _lastFastStandbyReady = standbyReady;
    _emitState(
      _state.copyWith(
        status: status,
        track: updatedTrack,
        position: Duration(milliseconds: posMs < 0 ? 0 : posMs),
        seekEpoch: seekEpoch,
        isSeeking: isSeeking,
        deviceLost: deviceLost,
        playbackEpoch: playbackEpoch > 0 ? playbackEpoch : _activeEpoch,
        swapGeneration: swapGen,
      ),
    );
    return true;
  }
}
