import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';

import '../models/playback_state.dart';
import '../models/scrobble_models.dart';
import 'audio_service.dart';

/// Tracks active playback playtime, sends "Now Playing" updates on track
/// changes, enforces universal scrobbling rules (<30s ignored, configurable
/// 50%-100% or 240s cap), and coordinates backlog status with Settings UI.
class ScrobbleController extends ChangeNotifier {
  static const int minEligibleDurationSecs = 30;
  static const int maxRequiredPlaySecs = 240;

  final AudioService audioService;
  final DateTime Function() _now;
  final Duration maxTickDelta;

  StreamSubscription<PlaybackState>? _stateSub;
  StreamSubscription<Duration>? _posSub;

  ScrobbleStatusSnapshot _status = ScrobbleStatusSnapshot.empty();
  bool _statusLoaded = false;
  bool _isFlushing = false;
  String? _lastActionNotice;
  bool _lastActionIsError = false;

  TrackInfo? _activeTrack;
  String? _activeTrackKey;
  int _startedAtEpochSec = 0;
  int _accumulatedPlayMs = 0;
  int? _lastPlayingTickMs;
  Duration _lastObservedPosition = Duration.zero;
  bool _nowPlayingSent = false;
  bool _submittedCurrentListen = false;

  Future<void> _opChain = Future<void>.value();
  bool _disposed = false;

  ScrobbleController({
    required this.audioService,
    DateTime Function()? now,
    this.maxTickDelta = const Duration(seconds: 30),
  }) : _now = now ?? DateTime.now {
    _stateSub = audioService.stateStream.listen(_onPlaybackState);
    _posSub = audioService.positionStream.listen(_onPositionTick);
    _onPlaybackState(audioService.currentState);
  }

  ScrobbleStatusSnapshot get status => _status;
  bool get statusLoaded => _statusLoaded;
  bool get isFlushing => _isFlushing;
  int get thresholdPercent => _status.thresholdPercent;
  int get totalPending => _status.totalPending;
  String? get lastActionNotice => _lastActionNotice;
  bool get lastActionIsError => _lastActionIsError;

  @visibleForTesting
  int get accumulatedPlayMs => _accumulatedPlayMs;

  @visibleForTesting
  bool get hasSubmittedCurrentListen => _submittedCurrentListen;

  Future<void> flushPendingWork() => _opChain;

  Future<void> initializeAfterDbReady() async {
    try {
      await audioService.dbReadyFuture;
    } catch (_) {}
    if (_disposed) return;
    await refreshStatus();
  }

  Future<void> refreshStatus() {
    return _enqueueOp(() async {
      if (_disposed) return;
      try {
        final next = await audioService.getScrobbleStatus();
        if (_disposed) return;
        _status = next;
        _statusLoaded = true;
        notifyListeners();
      } catch (_) {}
    });
  }

  Future<void> setThresholdPercent(int percent) {
    final clamped = percent.clamp(50, 100);
    return _enqueueOp(() async {
      if (_disposed) return;
      try {
        final saved = await audioService.setScrobbleThresholdPercent(clamped);
        final next = await audioService.getScrobbleStatus();
        if (_disposed) return;
        _status = saved != null
            ? ScrobbleStatusSnapshot(
                thresholdPercent: saved,
                totalPending: next.totalPending,
                services: next.services,
              )
            : next;
        _statusLoaded = true;
        notifyListeners();
      } catch (_) {}
    });
  }

  Future<ScrobbleConfigResult> configureService(
    ScrobbleServiceConfigurePayload request,
  ) {
    final completer = Completer<ScrobbleConfigResult>();
    unawaited(
      _enqueueOp(() async {
        if (_disposed) {
          completer.complete(const ScrobbleConfigResult(errorMessage: 'Disposed'));
          return;
        }
        try {
          final result = await audioService.configureScrobbleService(request);
          final next = await audioService.getScrobbleStatus();
          if (!_disposed) {
            _status = next;
            _statusLoaded = true;
            if (result.ok) {
              _lastActionIsError = false;
              _lastActionNotice = request.clearCredentials == true
                  ? '已登出 ${request.service.label}'
                  : '已儲存 ${request.service.label} 設定';
            } else {
              _lastActionIsError = true;
              _lastActionNotice = result.errorMessage;
            }
            notifyListeners();
          }
          completer.complete(result);
        } catch (e) {
          final res = ScrobbleConfigResult(errorMessage: e.toString());
          if (!_disposed) {
            _lastActionIsError = true;
            _lastActionNotice = e.toString();
            notifyListeners();
          }
          completer.complete(res);
        }
      }),
    );
    return completer.future;
  }

  Future<ScrobbleFlushReport> flushBacklog() {
    final completer = Completer<ScrobbleFlushReport>();
    if (!_isFlushing && !_disposed) {
      _isFlushing = true;
      notifyListeners();
    }
    unawaited(
      _enqueueOp(() async {
        try {
          final report = await audioService.flushScrobbleBacklog();
          final next = await audioService.getScrobbleStatus();
          if (!_disposed) {
            _status = next;
            _statusLoaded = true;
            _lastActionIsError = report.errors.isNotEmpty && report.submitted == 0;
            _lastActionNotice = report.submitted > 0
                ? '已補送 ${report.submitted} 筆紀錄，剩餘待補送 ${report.remainingPending} 筆'
                : (report.remainingPending > 0
                    ? '尚有 ${report.remainingPending} 筆待補送紀錄'
                    : '目前無待補送紀錄');
            _isFlushing = false;
            notifyListeners();
          }
          completer.complete(report);
        } catch (e) {
          if (!_disposed) {
            _isFlushing = false;
            _lastActionIsError = true;
            _lastActionNotice = '補送失敗：$e';
            notifyListeners();
          }
          completer.complete(ScrobbleFlushReport(errors: <String>[e.toString()]));
        }
      }),
    );
    return completer.future;
  }

  Future<void> _enqueueOp(Future<void> Function() task) {
    final next = _opChain.then((_) => task());
    _opChain = next.catchError((_) {});
    return next;
  }

  void _onPlaybackState(PlaybackState state) {
    if (_disposed) return;
    final nowMs = _now().millisecondsSinceEpoch;
    final track = state.track;
    final trackKey = track != null ? _trackIdentityKey(track) : null;

    if (trackKey != _activeTrackKey) {
      // Flush accumulated playing time for outgoing track before switching.
      if (_lastPlayingTickMs != null) {
        _addElapsedPlayMs(nowMs);
        _lastPlayingTickMs = null;
      }
      _maybeSubmitActiveTrack(forceAtBoundary: false);

      _activeTrack = track;
      _activeTrackKey = trackKey;
      _startedAtEpochSec = nowMs ~/ 1000;
      _accumulatedPlayMs = 0;
      _lastPlayingTickMs =
          state.status == PlaybackStatus.playing ? nowMs : null;
      _lastObservedPosition = state.position;
      _nowPlayingSent = false;
      _submittedCurrentListen = false;

      if (track != null && state.status == PlaybackStatus.playing) {
        _maybeSendNowPlaying(track);
      }
      return;
    }

    if (track == null) {
      _lastPlayingTickMs = null;
      return;
    }
    _activeTrack = track;

    if (state.status == PlaybackStatus.playing) {
      // Detect Repeat-One replay after a listen was already scrobbled.
      if (_submittedCurrentListen &&
          _lastObservedPosition.inMilliseconds >= 30000 &&
          state.position.inMilliseconds <= 5000) {
        _resetForNewListen(nowMs, state.position, playing: true);
        _maybeSendNowPlaying(track);
        return;
      }
      _addElapsedPlayMs(nowMs);
      _lastPlayingTickMs = nowMs;
      _lastObservedPosition = state.position;
      if (!_nowPlayingSent) {
        _maybeSendNowPlaying(track);
      }
      _maybeSubmitActiveTrack(forceAtBoundary: false);
    } else {
      if (_lastPlayingTickMs != null) {
        _addElapsedPlayMs(nowMs);
        _lastPlayingTickMs = null;
      }
      _lastObservedPosition = state.position;
      if (state.status == PlaybackStatus.ended) {
        _maybeSubmitActiveTrack(forceAtBoundary: true);
      }
    }
  }

  void _onPositionTick(Duration position) {
    if (_disposed) return;
    final state = audioService.currentState;
    final track = state.track;
    if (track == null || state.status != PlaybackStatus.playing) return;

    final trackKey = _trackIdentityKey(track);
    if (trackKey != _activeTrackKey) {
      _onPlaybackState(state.copyWith(position: position));
      return;
    }

    final nowMs = _now().millisecondsSinceEpoch;
    if (_submittedCurrentListen &&
        _lastObservedPosition.inMilliseconds >= 30000 &&
        position.inMilliseconds <= 5000) {
      _resetForNewListen(nowMs, position, playing: true);
      _maybeSendNowPlaying(track);
      return;
    }

    _addElapsedPlayMs(nowMs);
    _lastPlayingTickMs = nowMs;
    _lastObservedPosition = position;
    if (!_nowPlayingSent) {
      _maybeSendNowPlaying(track);
    }
    _maybeSubmitActiveTrack(forceAtBoundary: false);
  }

  void _resetForNewListen(
    int nowMs,
    Duration pos, {
    required bool playing,
  }) {
    _startedAtEpochSec = nowMs ~/ 1000;
    _accumulatedPlayMs = 0;
    _lastPlayingTickMs = playing ? nowMs : null;
    _lastObservedPosition = pos;
    _nowPlayingSent = false;
    _submittedCurrentListen = false;
  }

  void _addElapsedPlayMs(int nowMs) {
    final prev = _lastPlayingTickMs;
    if (prev == null) return;
    final rawDelta = nowMs - prev;
    if (rawDelta <= 0) return;
    final clamped = math.min(rawDelta, maxTickDelta.inMilliseconds);
    _accumulatedPlayMs += clamped;
  }

  void _maybeSendNowPlaying(TrackInfo track) {
    if (_nowPlayingSent || _disposed) return;
    if (_statusLoaded && !_status.hasActiveService) return;
    final sub = _buildSubmission(track, _startedAtEpochSec);
    if (sub == null) return;
    _nowPlayingSent = true;
    unawaited(_enqueueOp(() async {
      if (_disposed) return;
      try {
        await audioService.sendScrobbleNowPlaying(sub);
      } catch (_) {}
    }));
  }

  void _maybeSubmitActiveTrack({required bool forceAtBoundary}) {
    final track = _activeTrack;
    if (track == null || _submittedCurrentListen || _disposed) return;
    if (_statusLoaded && !_status.hasActiveService) return;

    final durSecs = track.duration.inSeconds;
    if (durSecs < minEligibleDurationSecs) return;

    final sub = _buildSubmission(track, _startedAtEpochSec);
    if (sub == null) return;

    final pct = _status.thresholdPercent.clamp(50, 100);
    final pctSecs = ((durSecs * pct) + 99) ~/ 100;
    final reqSecs = math.min(math.min(pctSecs, maxRequiredPlaySecs), durSecs);
    final reqMs = reqSecs * 1000;
    final graceMs = (forceAtBoundary && pct >= 100) ? 1500 : 0;

    if (_accumulatedPlayMs + graceMs < reqMs) return;

    _submittedCurrentListen = true;
    unawaited(_enqueueOp(() async {
      if (_disposed) return;
      try {
        await audioService.submitScrobbleTrack(sub);
        final next = await audioService.getScrobbleStatus();
        if (!_disposed) {
          _status = next;
          _statusLoaded = true;
          notifyListeners();
        }
      } catch (_) {}
    }));
  }

  static String _trackIdentityKey(TrackInfo track) {
    if (track.id.trim().isNotEmpty) return track.id.trim();
    return '${track.artist.trim().toLowerCase()}::${track.title.trim().toLowerCase()}';
  }

  static ScrobbleTrackSubmission? _buildSubmission(
    TrackInfo track,
    int timestampSec,
  ) {
    final artist = track.artist.trim();
    final title = track.title.trim();
    final durSecs = track.duration.inSeconds;
    if (artist.isEmpty || title.isEmpty || durSecs < minEligibleDurationSecs) {
      return null;
    }
    return ScrobbleTrackSubmission(
      artist: artist,
      track: title,
      album: track.album.trim().isNotEmpty ? track.album.trim() : null,
      albumArtist:
          track.albumArtist != null && track.albumArtist!.trim().isNotEmpty
          ? track.albumArtist!.trim()
          : null,
      durationSecs: durSecs,
      trackNumber: track.trackNumber,
      timestamp: timestampSec > 0 ? timestampSec : 0,
      isrc: track.isrc,
      sourceTrackId: track.id.trim().isNotEmpty ? track.id.trim() : null,
    );
  }

  @override
  void dispose() {
    if (_disposed) return;
    _disposed = true;
    unawaited(_stateSub?.cancel());
    _stateSub = null;
    unawaited(_posSub?.cancel());
    _posSub = null;
    super.dispose();
  }
}
