import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:material_ui/material_ui.dart';

class _TrackingMockAudioService extends MockAudioService {
  final List<bool> onlineLyricsCalls = <bool>[];

  @override
  void setOnlineLyricsEnabled(bool enabled) {
    onlineLyricsCalls.add(enabled);
  }
}

void main() {
  group('Online Lyrics (LRCLIB) Settings Persistence & UI', () {
    late Directory tempDir;
    late File testPrefsFile;
    late _TrackingMockAudioService audioService;
    late UiScaleController scaleController;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('online_lyrics_test_');
      testPrefsFile = File(
        '${tempDir.path}${Platform.pathSeparator}ui_prefs.json',
      );
      audioService = _TrackingMockAudioService();
      scaleController = UiScaleController(prefsFileOverride: testPrefsFile);
    });

    tearDown(() {
      audioService.dispose();
      scaleController.dispose();
      if (tempDir.existsSync()) {
        try {
          tempDir.deleteSync(recursive: true);
        } catch (_) {}
      }
    });

    test('UiScaleController defaults enableOnlineLyrics to true and persists false', () async {
      expect(scaleController.enableOnlineLyrics, isTrue);

      scaleController.setEnableOnlineLyrics(false);
      await Future<void>.delayed(const Duration(milliseconds: 50));

      final reloaded = UiScaleController(prefsFileOverride: testPrefsFile);
      addTearDown(reloaded.dispose);
      await reloaded.load();
      expect(reloaded.enableOnlineLyrics, isFalse);
    });

    testWidgets(
      'GeneralSettingsPanel renders LRCLIB switch and propagates toggle',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: GeneralSettingsPanel(
                audioService: audioService,
                scaleController: scaleController,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final switchFinder = find.byKey(
          const Key('switch_online_lyrics_lrclib'),
        );
        expect(switchFinder, findsOneWidget);
        expect(find.text('線上歌詞自動查詢（LRCLIB）'), findsOneWidget);
        expect(scaleController.enableOnlineLyrics, isTrue);

        await tester.ensureVisible(switchFinder);
        await tester.tap(switchFinder);
        await tester.pumpAndSettle();

        expect(scaleController.enableOnlineLyrics, isFalse);
        expect(audioService.onlineLyricsCalls, [false]);
      },
    );
  });
}
