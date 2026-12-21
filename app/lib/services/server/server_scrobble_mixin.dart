part of '../server_audio_service.dart';

/// Remote server mode placeholder for Scrobble APIs until dedicated REST routes
/// are exposed on `core-server`.
mixin _ServerScrobbleMixin on _ServerAudioServiceBase {
  @override
  Future<ScrobbleStatusSnapshot> getScrobbleStatus() async =>
      ScrobbleStatusSnapshot.empty();

  @override
  Future<ScrobbleConfigResult> configureScrobbleService(
    ScrobbleServiceConfigurePayload request,
  ) async =>
      const ScrobbleConfigResult(
        errorMessage: '遠端模式暫不支援變更 Scrobble 憑證設定，請於本機核心端設定',
      );

  @override
  Future<int?> setScrobbleThresholdPercent(int thresholdPercent) async => null;

  @override
  Future<bool> sendScrobbleNowPlaying(
    ScrobbleTrackSubmission submission,
  ) async => false;

  @override
  Future<ScrobbleFlushReport> submitScrobbleTrack(
    ScrobbleTrackSubmission submission,
  ) async => const ScrobbleFlushReport();

  @override
  Future<ScrobbleFlushReport> flushScrobbleBacklog() async =>
      const ScrobbleFlushReport();

  @override
  Future<List<SkipSegment>> fetchSponsorBlockSegments({
    required String videoId,
    required List<SponsorBlockCategory> categories,
    double? durationSecs,
  }) async => const <SkipSegment>[];

  @override
  void setDiscordRpcConfig({
    required bool enabled,
    required bool showPlatformSource,
    String? clientId,
  }) {}

  @override
  void updateDiscordRpcPresence(Map<String, dynamic> payload) {}

  @override
  void shutdownDiscordRpc() {}
}
