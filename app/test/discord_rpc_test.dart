import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/protocol/protocol_models.dart';
import 'package:lumina_app/services/discord_rpc_coordinator.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/playback/mock_playback_backend.dart';
import 'package:lumina_app/services/playback/playback_controller.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  test(
    'DiscordRpcCoordinator pushes config, playback transitions, and cleans up',
    () async {
      var fakeNow = 1700000000000;
      final audio = MockAudioService();
      final backend = MockPlaybackBackend(nowMs: () => fakeNow);
      final playback = PlaybackController(
        backend: backend,
        nowMs: () => fakeNow,
        enableAutoTicker: false,
        trackSwitchDebounce: Duration.zero,
        seekDebounce: Duration.zero,
      );
      final scale = UiScaleController();

      final coordinator = DiscordRpcCoordinator(
        audioService: audio,
        playbackController: playback,
        scaleController: scale,
        nowMs: () => fakeNow,
      );

      expect(audio.mockDiscordRpcConfigs.length, 1);
      expect(audio.mockDiscordRpcConfigs.last['enabled'], isTrue);
      expect(audio.mockDiscordRpcConfigs.last['show_platform_source'], isTrue);
      expect(audio.mockDiscordRpcUpdates, isEmpty);

      const t1 = ProtocolTrackMetadata(
        trackId: 'qobuz:101',
        providerId: 'qobuz',
        title: 'Daydream',
        artist: 'Tycho',
        album: 'Awake',
        coverUrl: 'https://static.qobuz.com/cover.jpg',
        durationMs: 240000,
      );

      await playback.play(t1);
      await playback.flush();
      await Future<void>.delayed(Duration.zero);

      expect(audio.mockDiscordRpcUpdates.length, 1);
      expect(audio.mockDiscordRpcUpdates.last['status'], 'playing');
      expect(audio.mockDiscordRpcUpdates.last['title'], 'Daydream');
      expect(audio.mockDiscordRpcUpdates.last['provider_id'], 'qobuz');

      // Seek jump triggers update immediately.
      await playback.seek(const Duration(milliseconds: 45000));
      await playback.flush();
      await Future<void>.delayed(Duration.zero);
      expect(audio.mockDiscordRpcUpdates.length, 2);
      expect(audio.mockDiscordRpcUpdates.last['position_ms'], 45000);

      // Pause then stop -> emits paused then stopped.
      await playback.pause();
      await playback.flush();
      await Future<void>.delayed(Duration.zero);
      expect(audio.mockDiscordRpcUpdates.length, 3);
      expect(audio.mockDiscordRpcUpdates.last['status'], 'paused');

      // Toggle platform display & disable/re-enable Discord RPC.
      scale.setDiscordShowPlatformSource(false);
      expect(audio.mockDiscordRpcConfigs.length, 2);
      expect(
        audio.mockDiscordRpcConfigs.last['show_platform_source'],
        isFalse,
      );

      scale.setEnableDiscordRpc(false);
      expect(audio.mockDiscordRpcConfigs.length, 3);
      expect(audio.mockDiscordRpcConfigs.last['enabled'], isFalse);

      scale.setEnableDiscordRpc(true);
      expect(audio.mockDiscordRpcConfigs.length, 4);
      expect(audio.mockDiscordRpcUpdates.length, 4);

      await playback.stop();
      await playback.flush();
      await Future<void>.delayed(Duration.zero);
      expect(audio.mockDiscordRpcUpdates.last['status'], 'stopped');

      coordinator.dispose();
      expect(audio.mockDiscordRpcShutdownCount, 1);

      scale.dispose();
      await playback.dispose();
      await backend.dispose();
      audio.dispose();
    },
  );

  test('UiScaleController persists Discord RPC settings round-trip', () async {
    final tmpDir = await Directory.systemTemp.createTemp('lumina_discord_prefs_');
    try {
      final prefsFile = File(
        '${tmpDir.path}${Platform.pathSeparator}ui_prefs.json',
      );
      final ctrl = UiScaleController(prefsFileOverride: prefsFile);
      expect(ctrl.enableDiscordRpc, isTrue);
      expect(ctrl.discordShowPlatformSource, isTrue);

      ctrl.setEnableDiscordRpc(false);
      ctrl.setDiscordShowPlatformSource(false);
      ctrl.dispose();

      final decoded =
          jsonDecode(prefsFile.readAsStringSync()) as Map<String, dynamic>;
      expect(decoded['enable_discord_rpc'], isFalse);
      expect(decoded['discord_show_platform_source'], isFalse);

      final reloaded = UiScaleController(prefsFileOverride: prefsFile);
      await reloaded.load();
      expect(reloaded.enableDiscordRpc, isFalse);
      expect(reloaded.discordShowPlatformSource, isFalse);
      reloaded.dispose();
    } finally {
      if (tmpDir.existsSync()) {
        tmpDir.deleteSync(recursive: true);
      }
    }
  });

  testWidgets('GeneralSettingsPanel renders and toggles Discord RPC switches', (
    tester,
  ) async {
    final audio = MockAudioService();
    final scale = UiScaleController();

    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData.dark(),
        home: Scaffold(
          body: GeneralSettingsPanel(
            audioService: audio,
            scaleController: scale,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final rpcSwitch = find.byKey(const Key('switch_discord_rpc_enabled'));
    final platformSwitch = find.byKey(const Key('switch_discord_show_platform'));
    await tester.ensureVisible(rpcSwitch);
    expect(rpcSwitch, findsOneWidget);
    expect(platformSwitch, findsOneWidget);

    await tester.ensureVisible(platformSwitch);
    await tester.tap(platformSwitch);
    await tester.pumpAndSettle();
    expect(scale.discordShowPlatformSource, isFalse);

    await tester.ensureVisible(rpcSwitch);
    await tester.tap(rpcSwitch);
    await tester.pumpAndSettle();
    expect(scale.enableDiscordRpc, isFalse);

    // Turning Discord RPC off disables the dependent platform switch.
    await tester.ensureVisible(platformSwitch);
    await tester.tap(platformSwitch);
    await tester.pumpAndSettle();
    expect(scale.discordShowPlatformSource, isFalse);

    scale.dispose();
    audio.dispose();
  });
}
