part of '../ffi_audio_service.dart';

mixin _FfiScrobbleMixin on _FfiAudioServiceBase {
  bool get _useRemoteScrobbleClient =>
      _remoteClient != null && _connectionMode != ConnectionMode.localOrUsbDac;

  Map<String, dynamic>? _decodeScrobbleMap(String? raw) {
    if (_disposed || raw == null || raw.isEmpty) return null;
    final decoded = jsonDecode(raw);
    return decoded is Map ? Map<String, dynamic>.from(decoded) : null;
  }

  @override
  Future<ScrobbleStatusSnapshot> getScrobbleStatus() async {
    if (_useRemoteScrobbleClient) return _remoteClient!.getScrobbleStatus();
    if (!isNativeBound) return _delegate.getScrobbleStatus();
    final raw = await _callReadWorker<String>('scrobble_get_status');
    final map = _decodeScrobbleMap(raw);
    return map != null
        ? ScrobbleStatusSnapshot.fromJson(map)
        : ScrobbleStatusSnapshot.empty();
  }

  @override
  Future<ScrobbleConfigResult> configureScrobbleService(
    ScrobbleServiceConfigurePayload request,
  ) async {
    if (_useRemoteScrobbleClient) {
      return _remoteClient!.configureScrobbleService(request);
    }
    if (!isNativeBound) return _delegate.configureScrobbleService(request);
    final res = await _callWriteWorker<List<String?>>(
      'scrobble_configure_service',
      {'payloadJson': jsonEncode(request.toJson())},
    );
    if (_disposed || res == null || res.isEmpty) {
      return const ScrobbleConfigResult(errorMessage: 'Native configure failed');
    }
    final raw = res[0];
    final err = res.length > 1 ? res[1] : null;
    final map = _decodeScrobbleMap(raw);
    if (map != null) {
      return ScrobbleConfigResult(status: ScrobbleServiceStatus.fromJson(map));
    }
    return ScrobbleConfigResult(
      errorMessage: (err != null && err.trim().isNotEmpty)
          ? err.trim()
          : '設定失敗',
    );
  }

  @override
  Future<int?> setScrobbleThresholdPercent(int thresholdPercent) async {
    if (_useRemoteScrobbleClient) {
      return _remoteClient!.setScrobbleThresholdPercent(thresholdPercent);
    }
    if (!isNativeBound) {
      return _delegate.setScrobbleThresholdPercent(thresholdPercent);
    }
    final raw = await _callWriteWorker<String>('scrobble_set_threshold', {
      'thresholdPercent': thresholdPercent,
    });
    final map = _decodeScrobbleMap(raw);
    return (map?['threshold_percent'] as num?)?.toInt();
  }

  @override
  Future<bool> sendScrobbleNowPlaying(ScrobbleTrackSubmission submission) async {
    if (_useRemoteScrobbleClient) {
      return _remoteClient!.sendScrobbleNowPlaying(submission);
    }
    if (!isNativeBound) return _delegate.sendScrobbleNowPlaying(submission);
    final rc = await _callWriteWorker<int>('scrobble_now_playing', {
      'payloadJson': jsonEncode(submission.toJson()),
    });
    return !_disposed && rc == 0;
  }

  @override
  Future<ScrobbleFlushReport> submitScrobbleTrack(
    ScrobbleTrackSubmission submission,
  ) async {
    if (_useRemoteScrobbleClient) {
      return _remoteClient!.submitScrobbleTrack(submission);
    }
    if (!isNativeBound) return _delegate.submitScrobbleTrack(submission);
    final raw = await _callWriteWorker<String>('scrobble_submit', {
      'payloadJson': jsonEncode(submission.toJson()),
    });
    final map = _decodeScrobbleMap(raw);
    return map != null
        ? ScrobbleFlushReport.fromJson(map)
        : const ScrobbleFlushReport();
  }

  @override
  Future<ScrobbleFlushReport> flushScrobbleBacklog() async {
    if (_useRemoteScrobbleClient) {
      return _remoteClient!.flushScrobbleBacklog();
    }
    if (!isNativeBound) return _delegate.flushScrobbleBacklog();
    final raw = await _callWriteWorker<String>('scrobble_flush_backlog');
    final map = _decodeScrobbleMap(raw);
    return map != null
        ? ScrobbleFlushReport.fromJson(map)
        : const ScrobbleFlushReport();
  }

  @override
  Future<List<SkipSegment>> fetchSponsorBlockSegments({
    required String videoId,
    required List<SponsorBlockCategory> categories,
    double? durationSecs,
  }) async {
    if (!isNativeBound) {
      return _delegate.fetchSponsorBlockSegments(
        videoId: videoId,
        categories: categories,
        durationSecs: durationSecs,
      );
    }
    if (categories.isEmpty) return const <SkipSegment>[];
    final raw = await _callReadWorker<String>('ytm_sponsorblock_segments', {
      'payloadJson': jsonEncode(<String, dynamic>{
        'video_id': videoId,
        'categories': categories.map((c) => c.id).toList(growable: false),
        if (durationSecs != null && durationSecs > 0)
          'duration_secs': durationSecs,
      }),
    });
    if (_disposed || raw == null || raw.isEmpty) return const <SkipSegment>[];
    final decoded = jsonDecode(raw);
    if (decoded is List) {
      return decoded
          .whereType<Map>()
          .map((m) => SkipSegment.fromJson(Map<String, dynamic>.from(m)))
          .toList(growable: false);
    }
    return const <SkipSegment>[];
  }
}
