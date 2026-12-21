import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/audio_format.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/sponsorblock_models.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/sponsorblock_coordinator.dart';
import 'package:lumina_app/services/sponsorblock_settings_controller.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:lumina_app/ui/theme/lumina_tokens.dart';
import 'package:material_ui/material_ui.dart';

const AudioFormat _opusFormat = AudioFormat(
  codec: AudioCodec.opus,
  sampleRateHz: 48000,
  bitDepth: 16,
  channels: 2,
);

TrackInfo _ytmTrack(String videoId, {int durationSecs = 220}) => TrackInfo(
  id: 'ytm:$videoId',
  title: 'Test MV Track',
  artist: 'Test Artist',
  album: 'Test Album',
  duration: Duration(seconds: durationSecs),
  format: _opusFormat,
  providerName: 'YouTube Music',
);

TrackInfo _localTrack(String id) => TrackInfo(
  id: id,
  title: 'Local FLAC Track',
  artist: 'Local Artist',
  album: 'Local Album',
  duration: const Duration(seconds: 240),
  format: const AudioFormat(
    codec: AudioCodec.flac,
    sampleRateHz: 96000,
    bitDepth: 24,
    channels: 2,
  ),
  providerName: 'Local Library',
);

void main() {
  group('SponsorBlockCoordinator playback auto-skip', () {
    test('ignores non-YouTube tracks, auto-seeks matched segments once, and caches per videoId', () async {
      final audio = MockAudioService();
      final settings = SponsorBlockSettingsController();
      var fakeNowMs = 10_000;
      final skippedEvents = <(SkipSegment, String)>[];

      const vid = 'dQw4w9WgXcQ';
      audio.mockSponsorBlockSegmentsByVideoId[vid] = const <SkipSegment>[
        SkipSegment(
          startMs: 12000,
          endMs: 28000,
          category: SponsorBlockCategory.musicOfftopic,
        ),
        SkipSegment(
          startMs: 120000,
          endMs: 138000,
          category: SponsorBlockCategory.sponsor,
        ),
      ];

      final coord = SponsorBlockCoordinator(
        audioService: audio,
        settings: settings,
        nowMs: () => fakeNowMs,
        onSegmentSkipped: (seg, msg) => skippedEvents.add((seg, msg)),
      );
      addTearDown(() {
        coord.dispose();
        settings.dispose();
        audio.dispose();
      });

      // 1. Local track should never trigger SponsorBlock lookups.
      await audio.play(track: _localTrack('local-track-1'));
      await Future<void>.delayed(Duration.zero);
      expect(audio.mockSponsorBlockFetchedVideoIds, isEmpty);

      // 2. YouTube Music track fetches segments asynchronously.
      final ytm = _ytmTrack(vid);
      await audio.play(track: ytm);
      await Future<void>.delayed(const Duration(milliseconds: 10));
      expect(audio.mockSponsorBlockFetchedVideoIds, [vid]);
      expect(coord.activeSegments.length, 2);

      // Entering [12000, 28000) auto-seeks to 28000ms and emits notice.
      fakeNowMs += 1000;
      await audio.seek(const Duration(seconds: 13));
      await Future<void>.delayed(Duration.zero);
      expect(audio.currentState.position, const Duration(milliseconds: 28000));
      expect(skippedEvents.length, 1);
      expect(skippedEvents.first.$2, '已自動跳過非音樂片段');

      // Manual seek back into already-skipped segment does not loop!
      fakeNowMs += 2000;
      await audio.seek(const Duration(seconds: 15));
      await Future<void>.delayed(Duration.zero);
      expect(audio.currentState.position, const Duration(seconds: 15));
      expect(skippedEvents.length, 1);

      // Entering second segment skips to 138000ms.
      fakeNowMs += 2000;
      await audio.seek(const Duration(seconds: 125));
      await Future<void>.delayed(Duration.zero);
      expect(audio.currentState.position, const Duration(milliseconds: 138000));
      expect(skippedEvents.length, 2);
      expect(skippedEvents.last.$2, '已自動跳過贊助片段');

      // Switching away and back hits cache instead of querying network again.
      await audio.play(track: _localTrack('local-track-2'));
      await Future<void>.delayed(Duration.zero);
      await audio.play(track: ytm);
      await Future<void>.delayed(Duration.zero);
      expect(audio.mockSponsorBlockFetchedVideoIds.length, 1);
    });

    test('disabling SponsorBlock clears active segments and suppresses skipping', () async {
      final audio = MockAudioService();
      final settings = SponsorBlockSettingsController();
      const vid = 'abcDEF12345';
      audio.mockSponsorBlockSegmentsByVideoId[vid] = const <SkipSegment>[
        SkipSegment(
          startMs: 5000,
          endMs: 25000,
          category: SponsorBlockCategory.musicOfftopic,
        ),
      ];

      final coord = SponsorBlockCoordinator(
        audioService: audio,
        settings: settings,
      );
      addTearDown(() {
        coord.dispose();
        settings.dispose();
        audio.dispose();
      });

      await audio.play(track: _ytmTrack(vid));
      await Future<void>.delayed(const Duration(milliseconds: 10));
      expect(coord.activeSegments, isNotEmpty);

      settings.setEnabled(false);
      expect(coord.activeSegments, isEmpty);

      await audio.seek(const Duration(seconds: 10));
      await Future<void>.delayed(Duration.zero);
      expect(audio.currentState.position, const Duration(seconds: 10));
    });
  });

  group('GeneralSettingsPanel SponsorBlock UI', () {
    testWidgets(
      'toggles master switch and category chips and persists to file',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 960);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final tempDir = Directory.systemTemp.createTempSync('lumina_sb_ui_');
        addTearDown(() {
          if (tempDir.existsSync()) {
            tempDir.deleteSync(recursive: true);
          }
        });

        final prefsFile = File('${tempDir.path}/sponsorblock_prefs.json');
        final audio = MockAudioService();
        final scaleCtrl = UiScaleController(
          prefsFileOverride: File('${tempDir.path}/ui_prefs.json'),
        );
        final sbCtrl = SponsorBlockSettingsController(prefsFileOverride: prefsFile);
        addTearDown(() {
          sbCtrl.dispose();
          scaleCtrl.dispose();
          audio.dispose();
        });

        await tester.pumpWidget(
          MaterialApp(
            theme: LuminaTokens.buildDarkTheme(),
            home: Scaffold(
              body: GeneralSettingsPanel(
                audioService: audio,
                scaleController: scaleCtrl,
                sponsorBlockSettings: sbCtrl,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('YouTube Music 智慧跳段 (SponsorBlock)'), findsOneWidget);

        // Toggle 'intro' ON.
        final introChip = find.byKey(const Key('chip_sponsorblock_intro'));
        await tester.ensureVisible(introChip);
        await tester.tap(introChip);
        await tester.pumpAndSettle();
        expect(
          sbCtrl.enabledCategories.contains(SponsorBlockCategory.intro),
          isTrue,
        );

        // Toggle 'sponsor' OFF.
        final sponsorChip = find.byKey(const Key('chip_sponsorblock_sponsor'));
        await tester.ensureVisible(sponsorChip);
        await tester.tap(sponsorChip);
        await tester.pumpAndSettle();
        expect(
          sbCtrl.enabledCategories.contains(SponsorBlockCategory.sponsor),
          isFalse,
        );

        // Toggle master switch OFF.
        final masterSwitch = find.byKey(
          const Key('switch_ytm_sponsorblock_enabled'),
        );
        await tester.ensureVisible(masterSwitch);
        await tester.tap(masterSwitch);
        await tester.pumpAndSettle();
        expect(sbCtrl.enabled, isFalse);

        // Reload in a fresh controller to verify persistence.
        final reloaded = SponsorBlockSettingsController(prefsFileOverride: prefsFile);
        addTearDown(reloaded.dispose);
        await reloaded.load();
        expect(reloaded.enabled, isFalse);
        expect(
          reloaded.enabledCategories.contains(SponsorBlockCategory.intro),
          isTrue,
        );
        expect(
          reloaded.enabledCategories.contains(SponsorBlockCategory.sponsor),
          isFalse,
        );
      },
    );
  });
}
