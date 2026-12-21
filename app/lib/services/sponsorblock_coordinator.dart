import 'dart:async';

import '../models/playback_state.dart';
import '../models/sponsorblock_models.dart';
import 'audio_service.dart';
import 'sponsorblock_settings_controller.dart';
import 'streaming/providers/youtube_music_provider.dart';

/// Watches YouTube Music playback progress, fetches SponsorBlock skip segments
/// asynchronously via SHA-256 privacy-prefix lookup, and auto-seeks past matched
/// non-music/sponsor segments without blocking initial track startup.
class SponsorBlockCoordinator {
  static const int _maxCacheEntries = 64;
  static const int _skipDebounceMs = 600;

  final AudioService audioService;
  final SponsorBlockSettingsController settings;
  final void Function(SkipSegment segment, String message)? onSegmentSkipped;
  final int Function() _nowMs;

  StreamSubscription<PlaybackState>? _stateSub;
  StreamSubscription<Duration>? _posSub;

  final Map<String, List<SkipSegment>> _cache = <String, List<SkipSegment>>{};

  String? _activeTrackKey;
  String? _activeVideoId;
  int _activeDurationMs = 0;
  PlaybackStatus _activeStatus = PlaybackStatus.stopped;
  int _activePositionMs = 0;
  int _lastObservedPositionMs = 0;
  int _fetchEpoch = 0;
  List<SkipSegment> _activeSegments = const <SkipSegment>[];
  final Set<String> _skippedKeys = <String>{};
  int _lastSkipWallClockMs = -1000000;
  bool _disposed = false;

  SponsorBlockCoordinator({
    required this.audioService,
    required this.settings,
    this.onSegmentSkipped,
    int Function()? nowMs,
  }) : _nowMs = nowMs ?? (() => DateTime.now().millisecondsSinceEpoch) {
    settings.addListener(_onSettingsChanged);
    _stateSub = audioService.stateStream.listen(_onPlaybackState);
    _posSub = audioService.positionStream.listen(_onPositionTick);
    _onPlaybackState(audioService.currentState);
  }

  List<SkipSegment> get activeSegments =>
      List<SkipSegment>.unmodifiable(_activeSegments);

  String? get activeVideoId => _activeVideoId;

  static String? extractYouTubeVideoId(TrackInfo track) {
    final rawId = track.id.trim();
    if (rawId.isEmpty) return null;
    final lowerId = rawId.toLowerCase();
    final lowerProv = track.providerName.trim().toLowerCase();
    final isYtmPrefix =
        lowerId.startsWith('ytm:') ||
        lowerId.startsWith('ytm_') ||
        lowerId.startsWith('youtube_music:') ||
        lowerId.startsWith('streaming:youtube_music:');
    final isYtmProvider = lowerProv.contains('youtube');
    if (!isYtmPrefix && !isYtmProvider) {
      return null;
    }
    return YouTubeMusicProvider.tryExtractCleanVideoId(
      rawId,
      filePath: track.filePath,
    );
  }

  void _onSettingsChanged() {
    if (_disposed) return;
    _fetchEpoch++;
    if (!settings.enabled || settings.enabledCategories.isEmpty) {
      _activeSegments = const <SkipSegment>[];
      return;
    }
    final videoId = _activeVideoId;
    if (videoId == null) return;
    _startLookupForActiveTrack(videoId, _activeDurationMs);
  }

  void _onPlaybackState(PlaybackState state) {
    if (_disposed) return;
    final track = state.track;
    final nextTrackKey = track?.id.trim();
    final nextVideoId = track != null ? extractYouTubeVideoId(track) : null;
    _activeStatus = state.status;
    _activeDurationMs = track?.duration.inMilliseconds ?? 0;

    if (nextTrackKey != _activeTrackKey || nextVideoId != _activeVideoId) {
      _activeTrackKey = nextTrackKey;
      _activeVideoId = nextVideoId;
      _activeSegments = const <SkipSegment>[];
      _skippedKeys.clear();
      _activePositionMs = state.position.inMilliseconds;
      _lastObservedPositionMs = _activePositionMs;
      _fetchEpoch++;

      if (nextVideoId != null &&
          settings.enabled &&
          settings.enabledCategories.isNotEmpty) {
        _startLookupForActiveTrack(nextVideoId, _activeDurationMs);
      }
      return;
    }

    final posMs = state.position.inMilliseconds;
    // Detect Repeat-One replay from near-start after reaching >=30s.
    if (_skippedKeys.isNotEmpty &&
        _lastObservedPositionMs >= 30000 &&
        posMs <= 3000 &&
        state.status == PlaybackStatus.playing) {
      _skippedKeys.clear();
    }
    _activePositionMs = posMs;
    _lastObservedPositionMs = posMs;
    _evaluateSkip(posMs);
  }

  void _onPositionTick(Duration position) {
    if (_disposed) return;
    final state = audioService.currentState;
    if (state.track?.id.trim() != _activeTrackKey) {
      _onPlaybackState(state.copyWith(position: position));
      return;
    }
    _activeStatus = state.status;
    final posMs = position.inMilliseconds;
    if (_skippedKeys.isNotEmpty &&
        _lastObservedPositionMs >= 30000 &&
        posMs <= 3000 &&
        state.status == PlaybackStatus.playing) {
      _skippedKeys.clear();
    }
    _activePositionMs = posMs;
    _lastObservedPositionMs = posMs;
    _evaluateSkip(posMs);
  }

  void _startLookupForActiveTrack(String videoId, int durationMs) {
    final categories = settings.sortedCategories;
    if (categories.isEmpty) return;

    final catsKey = categories.map((c) => c.id).join(',');
    final cacheKey = '$videoId|$catsKey';
    final cached = _cache[cacheKey];
    if (cached != null) {
      _activeSegments = cached;
      _evaluateSkip(_activePositionMs);
      return;
    }

    final epoch = ++_fetchEpoch;
    final durationSecs = durationMs > 0 ? durationMs / 1000.0 : null;
    unawaited(
      audioService
          .fetchSponsorBlockSegments(
            videoId: videoId,
            categories: categories,
            durationSecs: durationSecs,
          )
          .then((segments) {
            if (_disposed ||
                epoch != _fetchEpoch ||
                _activeVideoId != videoId ||
                !settings.enabled) {
              return;
            }
            _rememberCache(cacheKey, segments);
            _activeSegments = segments;
            _evaluateSkip(_activePositionMs);
          })
          .catchError((_) {}),
    );
  }

  void _rememberCache(String key, List<SkipSegment> segments) {
    _cache.remove(key);
    while (_cache.length >= _maxCacheEntries) {
      _cache.remove(_cache.keys.first);
    }
    _cache[key] = List<SkipSegment>.unmodifiable(segments);
  }

  void _evaluateSkip(int positionMs) {
    if (_disposed ||
        !settings.enabled ||
        _activeVideoId == null ||
        _activeStatus != PlaybackStatus.playing ||
        _activeSegments.isEmpty) {
      return;
    }
    final nowMs = _nowMs();
    if ((nowMs - _lastSkipWallClockMs) < _skipDebounceMs) {
      return;
    }

    for (final seg in _activeSegments) {
      if (_skippedKeys.contains(seg.key)) continue;
      if (!seg.containsPositionMs(positionMs)) continue;

      var targetMs = seg.endMs;
      if (_activeDurationMs > 0 && targetMs > _activeDurationMs) {
        targetMs = _activeDurationMs;
      }
      if (targetMs <= positionMs) continue;

      _skippedKeys.add(seg.key);
      _lastSkipWallClockMs = nowMs;
      onSegmentSkipped?.call(seg, seg.toastMessage);
      unawaited(audioService.seek(Duration(milliseconds: targetMs)));
      return;
    }
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    settings.removeListener(_onSettingsChanged);
    unawaited(_stateSub?.cancel());
    _stateSub = null;
    unawaited(_posSub?.cancel());
    _posSub = null;
  }
}
