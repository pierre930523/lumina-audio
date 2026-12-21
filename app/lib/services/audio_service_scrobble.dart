part of 'audio_service.dart';

/// Bidirectional Scrobbling & Offline Backlog service contract.
mixin AudioServiceScrobbleMixin {
  Future<ScrobbleStatusSnapshot> getScrobbleStatus() async =>
      ScrobbleStatusSnapshot.empty();

  Future<ScrobbleConfigResult> configureScrobbleService(
    ScrobbleServiceConfigurePayload request,
  ) async => const ScrobbleConfigResult(errorMessage: 'Not supported');

  Future<int?> setScrobbleThresholdPercent(int thresholdPercent) async => null;

  Future<bool> sendScrobbleNowPlaying(
    ScrobbleTrackSubmission submission,
  ) async => false;

  Future<ScrobbleFlushReport> submitScrobbleTrack(
    ScrobbleTrackSubmission submission,
  ) async => const ScrobbleFlushReport();

  Future<ScrobbleFlushReport> flushScrobbleBacklog() async =>
      const ScrobbleFlushReport();

  Future<List<SkipSegment>> fetchSponsorBlockSegments({
    required String videoId,
    required List<SponsorBlockCategory> categories,
    double? durationSecs,
  }) async => const <SkipSegment>[];

  void setDiscordRpcConfig({
    required bool enabled,
    required bool showPlatformSource,
    String? clientId,
  }) {}

  void updateDiscordRpcPresence(Map<String, dynamic> payload) {}

  void shutdownDiscordRpc() {}
}
