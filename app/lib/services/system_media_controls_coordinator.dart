import 'dart:async';

import '../models/protocol/protocol_models.dart';
import '../models/system_media_event.dart';
import 'audio_service.dart';
import 'desktop_window_controller.dart';
import 'playback/playback_controller.dart';
import 'ui_scale_controller.dart';

/// Bridges OS media controls (Windows SMTC, macOS Now Playing, Linux MPRIS)
/// with [PlaybackController], [AudioService], and [UiScaleController].
class SystemMediaControlsCoordinator {
  final AudioService audioService;
  final PlaybackController playbackController;
  final UiScaleController scaleController;
  final DesktopWindowController? windowController;
  final int Function() _nowMs;

  StreamSubscription<ProtocolPlaybackState>? _stateSub;
  StreamSubscription<SystemMediaControlEvent>? _eventSub;

  bool _lastEnabled;
  String? _lastMetadataKey;
  PlaybackLifecycleState? _lastStatus;
  int _lastSeekEpoch = -1;
  int _lastPositionMs = 0;
  int _lastPushedAtMs = 0;
  bool _disposed = false;

  SystemMediaControlsCoordinator({
    required this.audioService,
    required this.playbackController,
    required this.scaleController,
    this.windowController,
    int Function()? nowMs,
  }) : _nowMs = nowMs ?? (() => DateTime.now().millisecondsSinceEpoch),
       _lastEnabled = scaleController.enableSystemMediaControls {
    audioService.setSystemMediaControlsEnabled(_lastEnabled);
    _stateSub = playbackController.stateStream.listen(_onPlaybackState);
    _eventSub = audioService.systemMediaEventStream.listen(_onMediaEvent);
    scaleController.addListener(_onSettingsChanged);
    if (_lastEnabled) {
      _syncFromState(playbackController.currentState, forceSync: true);
    }
  }

  void _onSettingsChanged() {
    if (_disposed) return;
    final enabled = scaleController.enableSystemMediaControls;
    if (enabled == _lastEnabled) return;
    _lastEnabled = enabled;
    audioService.setSystemMediaControlsEnabled(enabled);
    if (enabled) {
      _lastMetadataKey = null;
      _lastStatus = null;
      _syncFromState(playbackController.currentState, forceSync: true);
    }
  }

  void _onPlaybackState(ProtocolPlaybackState state) {
    if (_disposed || !_lastEnabled) return;
    _syncFromState(state);
  }

  void _syncFromState(
    ProtocolPlaybackState state, {
    bool forceSync = false,
  }) {
    if (_disposed || !_lastEnabled) return;

    final track = state.track;
    final durationMs = state.durationMs > 0
        ? state.durationMs
        : (track?.durationMs ?? 0);

    if (track != null) {
      final coverUrl = track.coverUrl?.trim() ?? '';
      final filePath = track.uri?.trim() ?? '';
      final metaKey =
          '${track.trackId}|${track.title}|${track.artist}|${track.album}|$durationMs|$coverUrl|$filePath';
      if (forceSync || metaKey != _lastMetadataKey) {
        _lastMetadataKey = metaKey;
        audioService.updateNativeMediaMetadata(<String, dynamic>{
          'track_id': track.trackId,
          'title': track.title,
          'artist': track.artist,
          'album': track.album,
          'duration_ms': durationMs,
          if (coverUrl.isNotEmpty) 'cover_url': coverUrl,
          if (filePath.isNotEmpty) 'file_path': filePath,
        });
      }
    } else if (_lastMetadataKey != 'none' &&
        (state.status == PlaybackLifecycleState.stopped ||
            state.status == PlaybackLifecycleState.uninitialized)) {
      _lastMetadataKey = 'none';
      audioService.updateNativeMediaMetadata(const <String, dynamic>{
        'track_id': '',
        'title': 'Lumina Audio',
        'artist': '',
        'album': '',
        'duration_ms': 0,
      });
    }

    final mappedStatus = _mapStatus(state.status, hasTrack: track != null);
    final rawPos = state.positionMs < 0 ? 0 : state.positionMs;
    final clampedPos =
        (durationMs > 0 && rawPos > durationMs) ? durationMs : rawPos;
    final now = _nowMs();

    final statusChanged = _lastStatus == null || state.status != _lastStatus;
    final seekChanged = state.seekEpoch != _lastSeekEpoch;
    final expectedPos =
        _lastStatus == PlaybackLifecycleState.playing
            ? _lastPositionMs + (now - _lastPushedAtMs).clamp(0, 600000)
            : _lastPositionMs;
    final jumped = (clampedPos - expectedPos).abs() >= 1500;

    if (!forceSync && !statusChanged && !seekChanged && !jumped) {
      return;
    }

    _lastStatus = state.status;
    _lastSeekEpoch = state.seekEpoch;
    _lastPositionMs = clampedPos;
    _lastPushedAtMs = now;

    audioService.updateNativeMediaPlayback(<String, dynamic>{
      'status': mappedStatus,
      'position_ms': mappedStatus == 'stopped' ? 0 : clampedPos,
      'duration_ms': durationMs,
      'force_sync': forceSync || seekChanged || jumped,
    });
  }

  static String _mapStatus(
    PlaybackLifecycleState status, {
    required bool hasTrack,
  }) {
    if (!hasTrack) return 'stopped';
    return switch (status) {
      PlaybackLifecycleState.playing ||
      PlaybackLifecycleState.buffering ||
      PlaybackLifecycleState.loading ||
      PlaybackLifecycleState.seeking => 'playing',
      PlaybackLifecycleState.paused => 'paused',
      PlaybackLifecycleState.stopped ||
      PlaybackLifecycleState.uninitialized ||
      PlaybackLifecycleState.ended ||
      PlaybackLifecycleState.error => 'stopped',
    };
  }

  void _onMediaEvent(SystemMediaControlEvent event) {
    if (_disposed || !_lastEnabled) return;
    switch (event.action) {
      case SystemMediaAction.play:
        final st = playbackController.currentState;
        if (st.status == PlaybackLifecycleState.playing ||
            st.status == PlaybackLifecycleState.buffering ||
            st.status == PlaybackLifecycleState.loading) {
          return;
        }
        if (st.status == PlaybackLifecycleState.paused) {
          unawaited(playbackController.resume());
        } else if (st.track != null) {
          unawaited(playbackController.play(st.track!));
        } else {
          final q = playbackController.currentQueue;
          if (q.items.isNotEmpty) {
            final idx = (q.currentIndex ?? 0).clamp(0, q.items.length - 1);
            unawaited(playbackController.play(q.items[idx].track));
          } else {
            unawaited(playbackController.resume());
          }
        }
      case SystemMediaAction.pause:
        unawaited(playbackController.pause());
      case SystemMediaAction.toggle:
        unawaited(playbackController.togglePlayPause());
      case SystemMediaAction.next:
        unawaited(playbackController.next());
      case SystemMediaAction.previous:
        unawaited(playbackController.previous());
      case SystemMediaAction.stop:
        unawaited(playbackController.stop());
      case SystemMediaAction.setPosition:
        final posMs = event.positionMs;
        if (posMs != null) {
          final durMs = playbackController.currentState.durationMs;
          var target = posMs < 0 ? 0 : posMs;
          if (durMs > 0 && target > durMs) {
            target = durMs;
          }
          unawaited(playbackController.seek(Duration(milliseconds: target)));
        }
      case SystemMediaAction.seekBy:
        final deltaMs = event.deltaMs ?? 0;
        final state = playbackController.currentState;
        final durMs = state.durationMs > 0
            ? state.durationMs
            : (state.track?.durationMs ?? 0);
        final curMs = playbackController.currentPosition.inMilliseconds;
        var target = curMs + deltaMs;
        if (target < 0) target = 0;
        if (durMs > 0 && target > durMs) target = durMs;
        unawaited(playbackController.seek(Duration(milliseconds: target)));
      case SystemMediaAction.raise:
        final wc = windowController;
        if (wc != null) {
          unawaited(wc.show().then((_) => wc.focus()));
        }
    }
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    scaleController.removeListener(_onSettingsChanged);
    unawaited(_stateSub?.cancel());
    _stateSub = null;
    unawaited(_eventSub?.cancel());
    _eventSub = null;
    if (_lastEnabled) {
      audioService.updateNativeMediaPlayback(const <String, dynamic>{
        'status': 'stopped',
        'position_ms': 0,
        'force_sync': true,
      });
    }
  }
}
