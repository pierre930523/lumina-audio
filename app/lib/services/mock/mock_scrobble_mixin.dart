part of '../mock_audio_service.dart';

mixin _MockScrobbleMixin on _MockAudioServiceBase {
  int _mockScrobbleThreshold = 50;
  final Map<ScrobbleServiceKind, ScrobbleServiceStatus> _mockScrobbleStates =
      <ScrobbleServiceKind, ScrobbleServiceStatus>{
        for (final k in ScrobbleServiceKind.values)
          k: ScrobbleServiceStatus(service: k),
      };
  final List<ScrobbleTrackSubmission> mockNowPlayingHistory =
      <ScrobbleTrackSubmission>[];
  final List<ScrobbleTrackSubmission> mockScrobbleHistory =
      <ScrobbleTrackSubmission>[];
  final List<ScrobbleTrackSubmission> _mockScrobbleBacklog =
      <ScrobbleTrackSubmission>[];
  bool mockSimulateOfflineScrobble = false;

  @override
  Future<ScrobbleStatusSnapshot> getScrobbleStatus() async {
    final services = ScrobbleServiceKind.values
        .map((k) => _mockScrobbleStates[k]!)
        .toList(growable: false);
    final totalPending = services.fold<int>(0, (acc, s) => acc + s.pendingCount);
    return ScrobbleStatusSnapshot(
      thresholdPercent: _mockScrobbleThreshold,
      totalPending: totalPending,
      services: services,
    );
  }

  @override
  Future<ScrobbleConfigResult> configureScrobbleService(
    ScrobbleServiceConfigurePayload request,
  ) async {
    final cur = _mockScrobbleStates[request.service]!;
    if (request.clearCredentials == true) {
      final cleared = ScrobbleServiceStatus(service: request.service);
      _mockScrobbleStates[request.service] = cleared;
      return ScrobbleConfigResult(status: cleared);
    }

    final hasAuthPayload =
        (request.token?.trim().isNotEmpty ?? false) ||
        (request.sessionKey?.trim().isNotEmpty ?? false) ||
        ((request.apiKey?.trim().isNotEmpty ?? false) &&
            (request.apiSecret?.trim().isNotEmpty ?? false) &&
            (request.password?.isNotEmpty ?? false));
    if (request.service == ScrobbleServiceKind.maloja &&
        hasAuthPayload &&
        !(request.baseUrl?.trim().isNotEmpty ?? cur.baseUrl?.isNotEmpty ?? false)) {
      return const ScrobbleConfigResult(
        errorMessage: 'Maloja 伺服器位址不可為空',
      );
    }
    final nextConfigured = cur.configured || hasAuthPayload;
    final nextStatus = cur.copyWith(
      enabled: request.enabled ?? (hasAuthPayload ? true : cur.enabled),
      configured: nextConfigured,
      baseUrl: request.baseUrl?.trim().isNotEmpty == true
          ? request.baseUrl!.trim()
          : cur.baseUrl,
      username: request.username?.trim().isNotEmpty == true
          ? request.username!.trim()
          : (hasAuthPayload && (cur.username?.isEmpty ?? true)
              ? 'mock_${request.service.id}_user'
              : cur.username),
      clearLastError: true,
    );
    _mockScrobbleStates[request.service] = nextStatus;
    return ScrobbleConfigResult(status: nextStatus);
  }

  @override
  Future<int?> setScrobbleThresholdPercent(int thresholdPercent) async {
    if (thresholdPercent < 50 || thresholdPercent > 100) return null;
    _mockScrobbleThreshold = thresholdPercent;
    return _mockScrobbleThreshold;
  }

  @override
  Future<bool> sendScrobbleNowPlaying(ScrobbleTrackSubmission submission) async {
    if (submission.durationSecs < 30) return false;
    final active = _mockScrobbleStates.values.where(
      (s) => s.enabled && s.configured,
    );
    if (active.isEmpty) return false;
    mockNowPlayingHistory.add(submission);
    return true;
  }

  @override
  Future<ScrobbleFlushReport> submitScrobbleTrack(
    ScrobbleTrackSubmission submission,
  ) async {
    if (submission.durationSecs < 30) {
      final total = _mockScrobbleStates.values.fold<int>(
        0,
        (a, s) => a + s.pendingCount,
      );
      return ScrobbleFlushReport(remainingPending: total);
    }
    final activeKinds = _mockScrobbleStates.values
        .where((s) => s.enabled && s.configured)
        .map((s) => s.service)
        .toList(growable: false);
    if (activeKinds.isEmpty) {
      return const ScrobbleFlushReport();
    }
    if (mockSimulateOfflineScrobble) {
      _mockScrobbleBacklog.add(submission);
      for (final kind in activeKinds) {
        final cur = _mockScrobbleStates[kind]!;
        _mockScrobbleStates[kind] = cur.copyWith(
          pendingCount: cur.pendingCount + 1,
          lastError: 'Simulated network timeout',
        );
      }
      final total = _mockScrobbleStates.values.fold<int>(
        0,
        (a, s) => a + s.pendingCount,
      );
      return ScrobbleFlushReport(
        deferredRetry: activeKinds.length,
        remainingPending: total,
        errors: const <String>['Simulated network timeout'],
      );
    }
    mockScrobbleHistory.add(submission);
    for (final kind in activeKinds) {
      final cur = _mockScrobbleStates[kind]!;
      _mockScrobbleStates[kind] = cur.copyWith(
        lastScrobbleAt: submission.timestamp,
        clearLastError: true,
      );
    }
    return flushScrobbleBacklog();
  }

  @override
  Future<ScrobbleFlushReport> flushScrobbleBacklog() async {
    if (mockSimulateOfflineScrobble) {
      final total = _mockScrobbleStates.values.fold<int>(
        0,
        (a, s) => a + s.pendingCount,
      );
      return ScrobbleFlushReport(
        deferredRetry: total,
        remainingPending: total,
      );
    }
    var submitted = 0;
    for (final entry in _mockScrobbleBacklog) {
      mockScrobbleHistory.add(entry);
    }
    _mockScrobbleBacklog.clear();
    for (final kind in ScrobbleServiceKind.values) {
      final cur = _mockScrobbleStates[kind]!;
      if (cur.pendingCount > 0) {
        submitted += cur.pendingCount;
        _mockScrobbleStates[kind] = cur.copyWith(
          pendingCount: 0,
          clearLastError: true,
        );
      }
    }
    return ScrobbleFlushReport(submitted: submitted, remainingPending: 0);
  }

  final Map<String, List<SkipSegment>> mockSponsorBlockSegmentsByVideoId =
      <String, List<SkipSegment>>{};
  final List<String> mockSponsorBlockFetchedVideoIds = <String>[];

  @override
  Future<List<SkipSegment>> fetchSponsorBlockSegments({
    required String videoId,
    required List<SponsorBlockCategory> categories,
    double? durationSecs,
  }) async {
    mockSponsorBlockFetchedVideoIds.add(videoId);
    final raw =
        mockSponsorBlockSegmentsByVideoId[videoId] ?? const <SkipSegment>[];
    if (raw.isEmpty || categories.isEmpty) return const <SkipSegment>[];
    final allowed = categories.toSet();
    return raw
        .where((seg) {
          if (allowed.contains(seg.category)) return true;
          return seg.categories.any(allowed.contains);
        })
        .toList(growable: false);
  }

  final List<Map<String, dynamic>> mockDiscordRpcConfigs =
      <Map<String, dynamic>>[];
  final List<Map<String, dynamic>> mockDiscordRpcUpdates =
      <Map<String, dynamic>>[];
  int mockDiscordRpcShutdownCount = 0;

  @override
  void setDiscordRpcConfig({
    required bool enabled,
    required bool showPlatformSource,
    String? clientId,
  }) {
    mockDiscordRpcConfigs.add(<String, dynamic>{
      'enabled': enabled,
      'show_platform_source': showPlatformSource,
      'client_id': ?clientId,
    });
  }

  @override
  void updateDiscordRpcPresence(Map<String, dynamic> payload) {
    mockDiscordRpcUpdates.add(Map<String, dynamic>.from(payload));
  }

  @override
  void shutdownDiscordRpc() {
    mockDiscordRpcShutdownCount++;
  }
}
