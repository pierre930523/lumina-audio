import 'dart:async';

import '../../models/protocol/protocol_models.dart';
import '../desktop_window_controller.dart';
import '../playback/playback_controller.dart';

/// Bridges Windows taskbar thumbnail toolbar actions and taskbar progress
/// updates between [DesktopWindowController] and [PlaybackController].
class DesktopTaskbarBridge {
  final DesktopWindowController windowController;
  final PlaybackController playbackController;
  final int Function() _nowMs;
  final int minProgressIntervalMs;
  final double minProgressDeltaPercent;

  late final void Function(String action) _boundAction = _handleTaskbarAction;
  StreamSubscription<ProtocolPlaybackState>? _stateSub;
  StreamSubscription<Duration>? _positionSub;

  bool? _lastSentIsPlaying;
  TaskbarProgressState? _lastSentProgressState;
  String? _lastSentTrackId;
  int _lastSentDurationMs = 0;
  int _lastSentPositionMs = 0;
  int _lastProgressSentAtMs = 0;
  bool _disposed = false;

  DesktopTaskbarBridge({
    required this.windowController,
    required this.playbackController,
    Stream<Duration>? positionStream,
    int Function()? nowMs,
    this.minProgressIntervalMs = 1000,
    this.minProgressDeltaPercent = 1.0,
  }) : _nowMs = nowMs ?? (() => DateTime.now().millisecondsSinceEpoch) {
    windowController.onTaskbarButtonAction = _boundAction;
    _stateSub = playbackController.stateStream.listen(_onPlaybackState);
    _positionSub = (positionStream ?? playbackController.positionStream).listen(
      _onPositionTick,
    );
    _syncFromState(playbackController.currentState);
  }

  void _handleTaskbarAction(String action) {
    if (_disposed) return;
    switch (action) {
      case 'previous':
        unawaited(playbackController.previous());
      case 'toggle_play_pause':
        unawaited(playbackController.togglePlayPause());
      case 'next':
        unawaited(playbackController.next());
    }
  }

  void _onPlaybackState(ProtocolPlaybackState state) {
    if (_disposed) return;
    _syncFromState(state);
  }

  void _onPositionTick(Duration position) {
    if (_disposed) return;
    _syncFromState(
      playbackController.currentState,
      overridePositionMs: position.inMilliseconds,
    );
  }

  void _syncFromState(
    ProtocolPlaybackState state, {
    int? overridePositionMs,
  }) {
    if (_disposed) return;

    final isPlaying = state.status == PlaybackLifecycleState.playing;
    if (isPlaying != _lastSentIsPlaying) {
      _lastSentIsPlaying = isPlaying;
      unawaited(windowController.updateTaskbarButtons(isPlaying: isPlaying));
    }

    final durationMs = state.durationMs > 0
        ? state.durationMs
        : (state.track?.durationMs ?? 0);
    final trackId =
        state.track?.trackId ?? state.trackId ?? state.currentTrackId;

    final TaskbarProgressState progressState;
    if (state.track == null || durationMs <= 0) {
      progressState = TaskbarProgressState.none;
    } else {
      switch (state.status) {
        case PlaybackLifecycleState.stopped:
        case PlaybackLifecycleState.uninitialized:
        case PlaybackLifecycleState.ended:
        case PlaybackLifecycleState.error:
          progressState = TaskbarProgressState.none;
        case PlaybackLifecycleState.paused:
          progressState = TaskbarProgressState.paused;
        case PlaybackLifecycleState.playing:
        case PlaybackLifecycleState.buffering:
        case PlaybackLifecycleState.loading:
        case PlaybackLifecycleState.seeking:
          progressState = TaskbarProgressState.normal;
      }
    }

    if (progressState == TaskbarProgressState.none) {
      if (_lastSentProgressState == TaskbarProgressState.none) {
        return;
      }
      _lastSentProgressState = TaskbarProgressState.none;
      _lastSentTrackId = trackId;
      _lastSentDurationMs = 0;
      _lastSentPositionMs = 0;
      _lastProgressSentAtMs = _nowMs();
      unawaited(
        windowController.updateTaskbarProgress(
          state: TaskbarProgressState.none,
          positionMs: 0,
          durationMs: 0,
        ),
      );
      return;
    }

    final rawPos = overridePositionMs ?? state.positionMs;
    final clampedPos =
        rawPos < 0 ? 0 : (rawPos > durationMs ? durationMs : rawPos);
    final now = _nowMs();

    final stateChanged =
        _lastSentProgressState == null ||
        progressState != _lastSentProgressState;
    final trackChanged =
        trackId != _lastSentTrackId || durationMs != _lastSentDurationMs;
    final deltaMs = clampedPos - _lastSentPositionMs;
    final deltaPercent = (deltaMs.abs() * 100.0) / durationMs;
    final isBackwardSeek = !trackChanged && clampedPos < _lastSentPositionMs;
    final isLargeJump = !trackChanged && deltaPercent >= 5.0;
    final reachedEnd =
        !trackChanged &&
        clampedPos >= durationMs &&
        _lastSentPositionMs < durationMs;
    final isSteadyThresholdMet =
        deltaPercent >= minProgressDeltaPercent &&
        (now - _lastProgressSentAtMs) >= minProgressIntervalMs;

    final shouldSend =
        stateChanged ||
        trackChanged ||
        isBackwardSeek ||
        isLargeJump ||
        reachedEnd ||
        isSteadyThresholdMet;
    if (!shouldSend) {
      return;
    }

    _lastSentProgressState = progressState;
    _lastSentTrackId = trackId;
    _lastSentDurationMs = durationMs;
    _lastSentPositionMs = clampedPos;
    _lastProgressSentAtMs = now;
    unawaited(
      windowController.updateTaskbarProgress(
        state: progressState,
        positionMs: clampedPos,
        durationMs: durationMs,
      ),
    );
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    unawaited(_stateSub?.cancel());
    _stateSub = null;
    unawaited(_positionSub?.cancel());
    _positionSub = null;
    if (windowController.onTaskbarButtonAction == _boundAction) {
      windowController.onTaskbarButtonAction = null;
    }
  }
}
