import 'dart:async';

import '../models/protocol/protocol_models.dart';
import 'audio_service.dart';
import 'playback/playback_controller.dart';
import 'ui_scale_controller.dart';

/// Synchronizes playback state, metadata, and user preferences with the native
/// Discord Rich Presence IPC worker.
class DiscordRpcCoordinator {
  final AudioService audioService;
  final PlaybackController playbackController;
  final UiScaleController scaleController;
  final int Function() _nowMs;

  StreamSubscription<ProtocolPlaybackState>? _stateSub;
  bool _lastEnabled;
  bool _lastShowPlatform;
  String? _lastMetadataKey;
  PlaybackLifecycleState? _lastStatus;
  int _lastSeekEpoch = -1;
  int _lastPositionMs = 0;
  int _lastPushedAtMs = 0;
  bool _disposed = false;

  DiscordRpcCoordinator({
    required this.audioService,
    required this.playbackController,
    required this.scaleController,
    int Function()? nowMs,
  }) : _nowMs = nowMs ?? (() => DateTime.now().millisecondsSinceEpoch),
       _lastEnabled = scaleController.enableDiscordRpc,
       _lastShowPlatform = scaleController.discordShowPlatformSource {
    audioService.setDiscordRpcConfig(
      enabled: _lastEnabled,
      showPlatformSource: _lastShowPlatform,
    );
    _stateSub = playbackController.stateStream.listen(_onPlaybackState);
    scaleController.addListener(_onSettingsChanged);
    if (_lastEnabled) {
      _syncFromState(playbackController.currentState, forceSync: true);
    }
  }

  void _onSettingsChanged() {
    if (_disposed) return;
    final enabled = scaleController.enableDiscordRpc;
    final showPlatform = scaleController.discordShowPlatformSource;
    if (enabled == _lastEnabled && showPlatform == _lastShowPlatform) return;

    final turnedOn = !_lastEnabled && enabled;
    _lastEnabled = enabled;
    _lastShowPlatform = showPlatform;
    audioService.setDiscordRpcConfig(
      enabled: enabled,
      showPlatformSource: showPlatform,
    );
    if (turnedOn) {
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
    final mappedStatus = _mapStatus(state.status, hasTrack: track != null);

    if (mappedStatus == 'stopped' || track == null) {
      final wasActive = _lastStatus != null && _lastMetadataKey != 'stopped';
      if (!wasActive) return;
      _lastMetadataKey = 'stopped';
      _lastStatus = state.status;
      _lastSeekEpoch = state.seekEpoch;
      _lastPositionMs = 0;
      _lastPushedAtMs = _nowMs();
      audioService.updateDiscordRpcPresence(const <String, dynamic>{
        'status': 'stopped',
        'title': '',
        'artist': '',
        'album': '',
        'position_ms': 0,
        'duration_ms': 0,
      });
      return;
    }

    final coverUrl = track.coverUrl?.trim() ?? '';
    final uri = track.uri?.trim() ?? '';
    final metaKey =
        '${track.trackId}|${track.providerId}|${track.title}|${track.artist}|${track.album}|$durationMs|$coverUrl|$uri';
    final metaChanged = metaKey != _lastMetadataKey;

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

    if (!forceSync && !metaChanged && !statusChanged && !seekChanged && !jumped) {
      return;
    }

    _lastMetadataKey = metaKey;
    _lastStatus = state.status;
    _lastSeekEpoch = state.seekEpoch;
    _lastPositionMs = clampedPos;
    _lastPushedAtMs = now;

    audioService.updateDiscordRpcPresence(<String, dynamic>{
      'status': mappedStatus,
      'title': track.title,
      'artist': track.artist,
      'album': track.album,
      'provider_id': track.providerId,
      if (coverUrl.isNotEmpty) 'cover_url': coverUrl,
      if (uri.isNotEmpty) 'uri': uri,
      'position_ms': clampedPos,
      'duration_ms': durationMs,
      'captured_at_unix_ms': now,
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

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    scaleController.removeListener(_onSettingsChanged);
    unawaited(_stateSub?.cancel());
    _stateSub = null;
    if (_lastEnabled) {
      audioService.updateDiscordRpcPresence(const <String, dynamic>{
        'status': 'stopped',
        'title': '',
        'artist': '',
        'album': '',
        'position_ms': 0,
        'duration_ms': 0,
      });
    }
    audioService.shutdownDiscordRpc();
  }
}
