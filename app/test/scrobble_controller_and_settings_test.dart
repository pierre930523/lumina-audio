import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/audio_format.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/scrobble_models.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/scrobble_controller.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:lumina_app/ui/theme/lumina_tokens.dart';
import 'package:material_ui/material_ui.dart';

const AudioFormat _cdFlac = AudioFormat(
  codec: AudioCodec.flac,
  sampleRateHz: 44100,
  bitDepth: 16,
  channels: 2,
);

TrackInfo _makeTrack(String id, String title, int durationSecs) => TrackInfo(
  id: id,
  title: title,
  artist: 'Max Richter',
  album: 'Sleep',
  duration: Duration(seconds: durationSecs),
  format: _cdFlac,
  providerName: 'Local Library',
);

class _FakeClock {
  DateTime current = DateTime.utc(2026, 12, 10, 12, 0, 0);
  DateTime call() => current;
  void advanceSeconds(int seconds) {
    current = current.add(Duration(seconds: seconds));
  }
}

void main() {
  group('ScrobbleController playback rules', () {
    test('ignores tracks shorter than 30s and submits at 50% or 240s cap', () async {
      final audio = MockAudioService();
      final clock = _FakeClock();
      final ctrl = ScrobbleController(audioService: audio, now: clock.call);
      addTearDown(() {
        ctrl.dispose();
        audio.dispose();
      });

      await ctrl.configureService(
        const ScrobbleServiceConfigurePayload(
          service: ScrobbleServiceKind.listenbrainz,
          enabled: true,
          token: 'lb_test_token',
        ),
      );

      // 1. Short track (25s) -> ignored completely
      final shortTrack = _makeTrack('t-short', 'Interlude', 25);
      await audio.play(track: shortTrack);
      clock.advanceSeconds(20);
      await audio.seek(const Duration(seconds: 20));
      await ctrl.flushPendingWork();
      expect(audio.mockNowPlayingHistory, isEmpty);
      expect(audio.mockScrobbleHistory, isEmpty);

      // 2. Normal 200s track -> Now Playing sent, 50% threshold = 100s
      final normalTrack = _makeTrack('t-norm', 'Dream 13', 200);
      await audio.play(track: normalTrack);
      await ctrl.flushPendingWork();
      expect(audio.mockNowPlayingHistory.map((e) => e.track), ['Dream 13']);

      // Seeking forward without playing does NOT satisfy threshold!
      await audio.seek(const Duration(seconds: 150));
      await ctrl.flushPendingWork();
      expect(audio.mockScrobbleHistory, isEmpty);

      // Pausing 60s freezes accumulation.
      await audio.pause();
      clock.advanceSeconds(60);
      await audio.play(track: normalTrack);
      for (final posSec in <int>[25, 50, 75, 99]) {
        clock.advanceSeconds(24);
        await audio.seek(Duration(seconds: posSec));
      }
      // 4 * 24s = 96s played + 3s = 99s (< 100s) -> not submitted yet.
      clock.advanceSeconds(3);
      await audio.seek(const Duration(seconds: 155));
      await ctrl.flushPendingWork();
      expect(ctrl.accumulatedPlayMs, 99000);
      expect(audio.mockScrobbleHistory, isEmpty);

      // 1 more second reaches 100s -> triggers submit once.
      clock.advanceSeconds(1);
      await audio.seek(const Duration(seconds: 156));
      await ctrl.flushPendingWork();
      expect(audio.mockScrobbleHistory.map((e) => e.track), ['Dream 13']);

      // Extra ticks in same listen session do not duplicate submit.
      clock.advanceSeconds(25);
      await audio.seek(const Duration(seconds: 181));
      await ctrl.flushPendingWork();
      expect(audio.mockScrobbleHistory.length, 1);

      // 3. Long 600s track with threshold set to 80% -> still capped at 240s!
      await ctrl.setThresholdPercent(80);
      final longTrack = _makeTrack('t-long', 'Dream 3', 600);
      await audio.play(track: longTrack);
      await ctrl.flushPendingWork();
      expect(audio.mockNowPlayingHistory.map((e) => e.track), ['Dream 13', 'Dream 3']);

      // Simulate realistic 25s ticks totaling 240s, then switch track to flush boundary.
      for (var i = 1; i <= 9; i++) {
        clock.advanceSeconds(25);
        await audio.seek(Duration(seconds: i * 25));
      }
      clock.advanceSeconds(15);
      final nextTrack = _makeTrack('t-next', 'Path 5', 180);
      await audio.play(track: nextTrack);
      await ctrl.flushPendingWork();
      expect(audio.mockScrobbleHistory.map((e) => e.track), ['Dream 13', 'Dream 3']);
      expect(
        audio.mockNowPlayingHistory.map((e) => e.track),
        ['Dream 13', 'Dream 3', 'Path 5'],
      );
    });

    test('retains backlog while offline and delivers when flushBacklog runs', () async {
      final audio = MockAudioService();
      final clock = _FakeClock();
      final ctrl = ScrobbleController(audioService: audio, now: clock.call);
      addTearDown(() {
        ctrl.dispose();
        audio.dispose();
      });

      await ctrl.configureService(
        const ScrobbleServiceConfigurePayload(
          service: ScrobbleServiceKind.lastfm,
          enabled: true,
          username: 'listener',
          apiKey: 'k',
          apiSecret: 's',
          sessionKey: 'sk',
        ),
      );

      audio.mockSimulateOfflineScrobble = true;
      final track = _makeTrack('t-off', 'Horizon Variations', 160);
      await audio.play(track: track);
      for (var i = 1; i <= 4; i++) {
        clock.advanceSeconds(20);
        await audio.seek(Duration(seconds: i * 20));
      }
      await ctrl.flushPendingWork();

      expect(audio.mockScrobbleHistory, isEmpty);
      expect(ctrl.totalPending, 1);

      audio.mockSimulateOfflineScrobble = false;
      final flush = await ctrl.flushBacklog();
      expect(flush.submitted, 1);
      expect(flush.remainingPending, 0);
      expect(ctrl.totalPending, 0);
      expect(audio.mockScrobbleHistory.map((e) => e.track), ['Horizon Variations']);
    });

    test('clamps single oversized clock jump to maxTickDelta', () async {
      final audio = MockAudioService();
      final clock = _FakeClock();
      final ctrl = ScrobbleController(audioService: audio, now: clock.call);
      addTearDown(() {
        ctrl.dispose();
        audio.dispose();
      });

      await ctrl.configureService(
        const ScrobbleServiceConfigurePayload(
          service: ScrobbleServiceKind.listenbrainz,
          enabled: true,
          token: 'lb_tok',
        ),
      );

      final track = _makeTrack('t-sleep', 'Weightless', 200);
      await audio.play(track: track);
      clock.advanceSeconds(180);
      await audio.seek(const Duration(seconds: 5));
      await ctrl.flushPendingWork();
      expect(ctrl.accumulatedPlayMs, 30000);
      expect(audio.mockScrobbleHistory, isEmpty);
    });
  });

  group('GeneralSettingsPanel Scrobbling UI', () {
    testWidgets(
      'configures services, adjusts threshold slider, toggles switches, and flushes backlog',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 960);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final tempDir = Directory.systemTemp.createTempSync('lumina_scrobble_ui_');
        addTearDown(() {
          if (tempDir.existsSync()) {
            tempDir.deleteSync(recursive: true);
          }
        });

        final audio = MockAudioService();
        final scaleCtrl = UiScaleController(
          prefsFileOverride: File('${tempDir.path}/ui_prefs.json'),
        );
        final scrobbleCtrl = ScrobbleController(audioService: audio);
        await scrobbleCtrl.refreshStatus();
        addTearDown(() {
          scrobbleCtrl.dispose();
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
                scrobbleController: scrobbleCtrl,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(find.text('播放紀錄同步與離線補發（Scrobbling）'), findsOneWidget);
        expect(find.byKey(const Key('text_scrobble_threshold_value')), findsOneWidget);
        expect(find.text('50%'), findsOneWidget);

        // Expand ListenBrainz and save token.
        final lbExpand = find.byKey(const Key('btn_scrobble_expand_listenbrainz'));
        await tester.ensureVisible(lbExpand);
        await tester.tap(lbExpand);
        await tester.pumpAndSettle();

        final lbTokenInput = find.byKey(const Key('input_scrobble_token_listenbrainz'));
        await tester.ensureVisible(lbTokenInput);
        await tester.enterText(lbTokenInput, 'lb_ui_token_99');

        final lbSave = find.byKey(const Key('btn_scrobble_save_listenbrainz'));
        await tester.ensureVisible(lbSave);
        await tester.tap(lbSave);
        await tester.pumpAndSettle();

        final lbStatus = scrobbleCtrl.status.statusFor(ScrobbleServiceKind.listenbrainz)!;
        expect(lbStatus.configured, isTrue);
        expect(lbStatus.enabled, isTrue);

        // Toggle ListenBrainz switch off then on.
        final lbSwitch = find.byKey(const Key('switch_scrobble_listenbrainz'));
        await tester.ensureVisible(lbSwitch);
        await tester.tap(lbSwitch);
        await tester.pumpAndSettle();
        expect(
          scrobbleCtrl.status.statusFor(ScrobbleServiceKind.listenbrainz)!.enabled,
          isFalse,
        );
        await tester.tap(lbSwitch);
        await tester.pumpAndSettle();
        expect(
          scrobbleCtrl.status.statusFor(ScrobbleServiceKind.listenbrainz)!.enabled,
          isTrue,
        );

        // Adjust threshold slider to 80%.
        final sliderFinder = find.byKey(const Key('slider_scrobble_threshold'));
        await tester.ensureVisible(sliderFinder);
        final slider = tester.widget<Slider>(sliderFinder);
        slider.onChangeEnd?.call(80);
        await tester.pumpAndSettle();
        expect(scrobbleCtrl.thresholdPercent, 80);
        expect(find.text('80%'), findsOneWidget);

        // Simulate 1 queued backlog item -> verify pending count shown -> click flush button.
        audio.mockSimulateOfflineScrobble = true;
        await audio.submitScrobbleTrack(
          const ScrobbleTrackSubmission(
            artist: 'Olafur Arnalds',
            track: 'Zero',
            durationSecs: 200,
            timestamp: 1700000100,
          ),
        );
        await scrobbleCtrl.refreshStatus();
        await tester.pumpAndSettle();
        expect(find.text('離線佇列待補送：1 筆'), findsOneWidget);

        audio.mockSimulateOfflineScrobble = false;
        final flushBtn = find.byKey(const Key('btn_scrobble_flush_now'));
        await tester.ensureVisible(flushBtn);
        await tester.tap(flushBtn);
        await tester.pumpAndSettle();
        expect(find.text('離線佇列待補送：0 筆'), findsOneWidget);
      },
    );
  });
}
