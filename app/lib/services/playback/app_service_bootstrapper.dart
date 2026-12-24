import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../../models/playback_state.dart';
import '../../models/sponsorblock_models.dart';
import '../../models/streaming_models.dart';
import '../ai_music_filter_service.dart';
import '../audio_service.dart';
import '../desktop_window/desktop_taskbar_bridge.dart';
import '../desktop_window_controller.dart';
import '../discord_rpc_coordinator.dart';
import '../local_ipc_coordinator.dart';
import '../local_ipc_host_service.dart';
import '../recommendation_settings_controller.dart';
import '../scrobble_controller.dart';
import '../sponsorblock_coordinator.dart';
import '../sponsorblock_settings_controller.dart';
import '../streaming/autoplay_controller.dart';
import '../streaming/cross_platform_track_router.dart';
import '../streaming/external_recommendation_providers.dart';
import '../streaming/recommendation_provider.dart';
import '../streaming/secure_credential_store.dart';
import '../streaming/streaming_manager.dart';
import '../streaming/streaming_playback_coordinator.dart';
import '../system_media_controls_coordinator.dart';
import '../ui_scale_controller.dart';
import 'ffi_playback_backend.dart';
import 'playback_backend.dart';
import 'playback_controller.dart';

/// Assembled playback/streaming/autoplay runtime session created outside of UI
/// widgets so `app/lib/ui/**` never imports or downcasts concrete backends
/// (`FfiAudioService`, `ServerAudioService`, `CoordinatingAudioService`).
class AppPlaybackSession {
  final AudioService rawAudioService;
  final AudioService effectiveAudioService;
  final StreamingManager streamingManager;
  final bool ownsStreamingManager;
  final RecommendationSettingsController recommendationSettings;
  final bool ownsRecommendationSettings;
  final AiMusicFilterService? aiMusicFilterService;
  final bool ownsAiMusicFilterService;
  final AutoplayController autoplayController;
  final bool ownsAutoplayController;
  final StreamingPlaybackCoordinator streamingCoordinator;
  final PlaybackBackend? ownedPlaybackBackend;
  final PlaybackController? playbackController;
  final DesktopTaskbarBridge? taskbarBridge;
  final SystemMediaControlsCoordinator? systemMediaCoordinator;
  final DiscordRpcCoordinator? discordRpcCoordinator;
  final ScrobbleController? scrobbleController;
  final bool ownsScrobbleController;
  final SponsorBlockSettingsController? sponsorBlockSettings;
  final bool ownsSponsorBlockSettings;
  final SponsorBlockCoordinator? sponsorBlockCoordinator;
  final LocalIpcCoordinator? localIpcCoordinator;

  bool _disposed = false;

  AppPlaybackSession({
    required this.rawAudioService,
    required this.effectiveAudioService,
    required this.streamingManager,
    required this.ownsStreamingManager,
    required this.recommendationSettings,
    required this.ownsRecommendationSettings,
    this.aiMusicFilterService,
    this.ownsAiMusicFilterService = true,
    required this.autoplayController,
    required this.ownsAutoplayController,
    required this.streamingCoordinator,
    this.ownedPlaybackBackend,
    this.playbackController,
    this.taskbarBridge,
    this.systemMediaCoordinator,
    this.discordRpcCoordinator,
    this.scrobbleController,
    this.ownsScrobbleController = true,
    this.sponsorBlockSettings,
    this.ownsSponsorBlockSettings = true,
    this.sponsorBlockCoordinator,
    this.localIpcCoordinator,
  });

  Future<void> handleStartupArgsIfNeeded() =>
      localIpcCoordinator?.handleStartupArgsIfNeeded() ?? Future<void>.value();

  Future<void> playTrack(
    TrackInfo track, {
    List<TrackInfo>? queueContext,
  }) =>
      streamingCoordinator.playTrack(track, queueContext: queueContext);

  void requestHoverPrefetch(TrackInfo track) =>
      streamingCoordinator.requestHoverPrefetch(track);

  Future<void> stopExternalHelpersForExit() async {
    await streamingCoordinator.ytDlpService.stopAll();
  }

  /// Exact clean-exit sequence: disposes coordinator, effective service,
  /// autoplay, stops yt-dlp helpers, detaches native hooks, awaits
  /// `streamingManager.disposeAsync()`, and finally disposes `rawAudioService`.
  Future<void> disposeForCleanExit({
    VoidCallback? beforeStreamingManagerDispose,
  }) async {
    if (_disposed) return;
    _disposed = true;
    systemMediaCoordinator?.dispose();
    discordRpcCoordinator?.dispose();
    localIpcCoordinator?.dispose();
    taskbarBridge?.dispose();
    if (ownsScrobbleController) {
      scrobbleController?.dispose();
    }
    sponsorBlockCoordinator?.dispose();
    if (ownsSponsorBlockSettings) {
      sponsorBlockSettings?.dispose();
    }
    if (playbackController != null) {
      await playbackController!.dispose();
    }
    if (ownedPlaybackBackend != null) {
      await ownedPlaybackBackend!.dispose();
    }
    streamingCoordinator.dispose();
    effectiveAudioService.dispose();
    if (ownsAutoplayController) {
      autoplayController.dispose();
    }
    await streamingCoordinator.ytDlpService.stopAll();
    rawAudioService.detachStreamingHooks();
    beforeStreamingManagerDispose?.call();
    await streamingManager.disposeAsync();
    if (ownsRecommendationSettings) {
      recommendationSettings.dispose();
    }
    if (ownsAiMusicFilterService) {
      aiMusicFilterService?.dispose();
    }
    rawAudioService.dispose();
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    systemMediaCoordinator?.dispose();
    discordRpcCoordinator?.dispose();
    localIpcCoordinator?.dispose();
    taskbarBridge?.dispose();
    if (ownsScrobbleController) {
      scrobbleController?.dispose();
    }
    sponsorBlockCoordinator?.dispose();
    if (ownsSponsorBlockSettings) {
      sponsorBlockSettings?.dispose();
    }
    if (playbackController != null) {
      unawaited(playbackController!.dispose());
    }
    if (ownedPlaybackBackend != null) {
      unawaited(ownedPlaybackBackend!.dispose());
    }
    streamingCoordinator.dispose();
    effectiveAudioService.dispose();
    if (ownsAutoplayController) {
      autoplayController.dispose();
    }
    if (ownsRecommendationSettings) {
      recommendationSettings.dispose();
    }
    if (ownsAiMusicFilterService) {
      aiMusicFilterService?.dispose();
    }
    rawAudioService.detachStreamingHooks();
    if (ownsStreamingManager) {
      streamingManager.dispose();
    }
  }
}

/// Composition helper living strictly in `app/lib/services/playback/` that wires
/// [AudioService], [StreamingManager], [AutoplayController], and
/// [StreamingPlaybackCoordinator] via capability methods on [AudioService].
class AppServiceBootstrapper {
  const AppServiceBootstrapper._();

  static AppPlaybackSession createSession({
    required AudioService audioService,
    StreamingManager? streamingManager,
    RecommendationSettingsController? recommendationSettings,
    ScrobbleController? scrobbleController,
    SponsorBlockSettingsController? sponsorBlockSettings,
    AutoplayController? autoplayController,
    DesktopWindowController? windowController,
    UiScaleController? scaleController,
    List<String> initialArgs = const <String>[],
    LocalIpcHostService? ipcHostOverride,
    void Function(TrackInfo track, ResolvedStreamResult result)?
        onStreamingNotice,
    void Function(TrackInfo track, String message, bool retryable)?
        onStreamingError,
    void Function(SkipSegment segment, String message)? onSponsorBlockSkipped,
  }) {
    final isTestEnv = Platform.environment.containsKey('FLUTTER_TEST');
    final ownsStreamingManager = streamingManager == null;
    final resolvedStreamingManager = streamingManager ??
        StreamingManager(
          credentialStore: isTestEnv ? MemorySecureCredentialStore() : null,
          l1CachePersistence:
              isTestEnv ? null : audioService.createL1CachePersistence(),
          waitDbReady:
              isTestEnv ? null : (() => audioService.dbReadyFuture),
          sidecarLifecycleBinder:
              isTestEnv ? null : audioService.createSidecarLifecycleBinder(),
          onHttp2Warmup:
              isTestEnv ? null : audioService.streamingHttp2WarmupCallback,
        );

    audioService.attachStreamingHooks(resolvedStreamingManager);

    final ownsRecommendationSettings = recommendationSettings == null;
    final resolvedRecommendationSettings = recommendationSettings ??
        RecommendationSettingsController(
          credentialStore: resolvedStreamingManager.credentialStore,
        );
    if (ownsRecommendationSettings) {
      unawaited(resolvedRecommendationSettings.load());
    }
    resolvedStreamingManager.youTubeMusicProvider?.setPreferAudioOnlyProvider(
      () => resolvedRecommendationSettings.preferAudioOnlyYtm,
    );
    final aiMusicFilterService = AiMusicFilterService(
      settings: resolvedRecommendationSettings,
    );
    if (!isTestEnv) {
      unawaited(aiMusicFilterService.initialize());
    }

    final ownsAutoplayController = autoplayController == null;
    final AutoplayController resolvedAutoplay;
    if (ownsAutoplayController) {
      final lastFm = LastFmRecommendationProvider(
        apiKeyProvider: () => resolvedRecommendationSettings.lastFmApiKey,
      );
      final listenBrainz = ListenBrainzRecommendationProvider(
        enabledProvider: () =>
            resolvedRecommendationSettings.listenBrainzEnabled,
      );
      final localMatcher = LocalLibraryTrackMatcher(
        searchLibrary: audioService.searchLibrary,
      );
      final trackRouter = CrossPlatformTrackRouter(
        providerLookup: resolvedStreamingManager.recommendationProviderFor,
        authStateLookup: (pid) =>
            resolvedStreamingManager.providerFor(pid)?.authState ??
            StreamingAuthState.disconnected,
        isAuthRequiredLookup: resolvedStreamingManager.authManager.isAuthRequired,
        isPlaybackAuthBlockedLookup:
            resolvedStreamingManager.authManager.isPlaybackAuthBlocked,
        isGuestCapableLookup:
            resolvedStreamingManager.authManager.isGuestPlaybackCapable,
        localMatcher: localMatcher.matchTrack,
        priorityOrderProvider: () =>
            resolvedRecommendationSettings.platformPriority,
      );
      resolvedAutoplay = AutoplayController(
        providerLookup: resolvedStreamingManager.recommendationProviderFor,
        externalProviders: <RecommendationProvider>[lastFm, listenBrainz],
        trackRouter: trackRouter,
        settings: resolvedRecommendationSettings,
        aiMusicFilter: aiMusicFilterService,
        isAuthRequiredLookup: resolvedStreamingManager.authManager.isAuthRequired,
        isGuestCapableLookup:
            resolvedStreamingManager.authManager.isGuestPlaybackCapable,
        authStateLookup: (pid) =>
            resolvedStreamingManager.providerFor(pid)?.authState ??
            StreamingAuthState.disconnected,
        allowBackgroundRefill: !isTestEnv || streamingManager != null,
      );
    } else {
      resolvedAutoplay = autoplayController;
    }

    final coordinator = StreamingPlaybackCoordinator(
      audioService: audioService,
      streamingManager: resolvedStreamingManager,
      autoplayController: resolvedAutoplay,
      onNotice: onStreamingNotice,
      onError: onStreamingError,
    );

    final effectiveService = CoordinatingAudioService(
      inner: audioService,
      coordinator: coordinator,
      disposeInner: false,
    );

    final sessionBackend = FfiPlaybackBackend(audioService: effectiveService);
    final sessionController = PlaybackController(
      backend: sessionBackend,
      enableAutoTicker: false,
      trackSwitchDebounce: Duration.zero,
    );
    final taskbarBridge = windowController != null
        ? DesktopTaskbarBridge(
            windowController: windowController,
            playbackController: sessionController,
            positionStream: effectiveService.positionStream,
          )
        : null;
    final systemMediaCoordinator = scaleController != null
        ? SystemMediaControlsCoordinator(
            audioService: effectiveService,
            playbackController: sessionController,
            scaleController: scaleController,
            windowController: windowController,
          )
        : null;
    final discordRpcCoordinator = scaleController != null
        ? DiscordRpcCoordinator(
            audioService: effectiveService,
            playbackController: sessionController,
            scaleController: scaleController,
          )
        : null;

    final ownsScrobbleController = scrobbleController == null;
    final resolvedScrobbleController =
        scrobbleController ?? ScrobbleController(audioService: effectiveService);
    if (ownsScrobbleController) {
      unawaited(resolvedScrobbleController.initializeAfterDbReady());
    }

    final ownsSponsorBlockSettings = sponsorBlockSettings == null;
    final resolvedSponsorBlockSettings =
        sponsorBlockSettings ?? SponsorBlockSettingsController();
    if (ownsSponsorBlockSettings) {
      unawaited(resolvedSponsorBlockSettings.load());
    }
    final sponsorBlockCoordinator = SponsorBlockCoordinator(
      audioService: effectiveService,
      settings: resolvedSponsorBlockSettings,
      onSegmentSkipped: onSponsorBlockSkipped,
    );
    final localIpcCoordinator = LocalIpcCoordinator(
      audioService: effectiveService,
      playbackController: sessionController,
      windowController: windowController,
      ipcHost:
          ipcHostOverride ??
          (audioService is LocalIpcHostService
              ? audioService as LocalIpcHostService
              : null),
      initialArgs: initialArgs,
      autoStartServer: !isTestEnv,
    );

    return AppPlaybackSession(
      rawAudioService: audioService,
      effectiveAudioService: effectiveService,
      streamingManager: resolvedStreamingManager,
      ownsStreamingManager: ownsStreamingManager,
      recommendationSettings: resolvedRecommendationSettings,
      ownsRecommendationSettings: ownsRecommendationSettings,
      aiMusicFilterService: aiMusicFilterService,
      ownsAiMusicFilterService: true,
      autoplayController: resolvedAutoplay,
      ownsAutoplayController: ownsAutoplayController,
      streamingCoordinator: coordinator,
      ownedPlaybackBackend: sessionBackend,
      playbackController: sessionController,
      taskbarBridge: taskbarBridge,
      systemMediaCoordinator: systemMediaCoordinator,
      discordRpcCoordinator: discordRpcCoordinator,
      scrobbleController: resolvedScrobbleController,
      ownsScrobbleController: ownsScrobbleController,
      sponsorBlockSettings: resolvedSponsorBlockSettings,
      ownsSponsorBlockSettings: ownsSponsorBlockSettings,
      sponsorBlockCoordinator: sponsorBlockCoordinator,
      localIpcCoordinator: localIpcCoordinator,
    );
  }
}
