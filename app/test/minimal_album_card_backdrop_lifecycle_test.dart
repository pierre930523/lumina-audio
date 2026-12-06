import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/home_dashboard_data_controller.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/ui/home/widgets/minimal_album_card.dart';
import 'package:lumina_app/ui/theme/lumina_tokens.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const sampleItem = HomeMediaCardItem(
    id: 'card-1',
    title: 'Midnight Echoes',
    subtitle: 'Lumina Ensemble',
  );

  Widget wrapCard({
    required MockAudioService audioService,
    bool minimalCoverMode = false,
    VoidCallback? onPlay,
  }) {
    return MaterialApp(
      theme: LuminaTokens.buildDarkTheme(),
      home: Scaffold(
        body: Center(
          child: SizedBox(
            width: 180,
            child: MinimalAlbumCard(
              item: sampleItem,
              audioService: audioService,
              minimalCoverMode: minimalCoverMode,
              onPlay: onPlay,
            ),
          ),
        ),
      ),
    );
  }

  FadeTransition findPlayBackdropFadeTransition(WidgetTester tester) {
    final backdropFinder = find.descendant(
      of: find.byType(MinimalAlbumCard),
      matching: find.byType(BackdropFilter),
    );
    expect(backdropFinder, findsOneWidget);
    final fadeFinder = find.ancestor(
      of: backdropFinder,
      matching: find.byType(FadeTransition),
    );
    expect(fadeFinder, findsWidgets);
    return tester.widget<FadeTransition>(fadeFinder.first);
  }

  group('MinimalAlbumCard BackdropFilter lazy mount & fade lifecycle', () {
    testWidgets(
      'idle MinimalAlbumCard mounts zero BackdropFilters in both standard and minimalCoverMode',
      (tester) async {
        final audioService = MockAudioService();
        addTearDown(audioService.dispose);

        await tester.pumpWidget(wrapCard(audioService: audioService));
        await tester.pumpAndSettle();

        expect(find.byType(BackdropFilter), findsNothing);
        expect(find.byKey(const Key('minimal_card_play_card-1')), findsNothing);

        await tester.pumpWidget(
          wrapCard(audioService: audioService, minimalCoverMode: true),
        );
        await tester.pumpAndSettle();

        expect(find.byType(BackdropFilter), findsNothing);
        expect(find.byKey(const Key('minimal_card_play_card-1')), findsNothing);
      },
    );

    testWidgets(
      'mounts BackdropFilter on hover, animates fade-in/out smoothly, handles rapid re-enter, and unmounts when dismissed',
      (tester) async {
        final prevStrategy = FocusManager.instance.highlightStrategy;
        FocusManager.instance.highlightStrategy =
            FocusHighlightStrategy.alwaysTraditional;
        addTearDown(() {
          FocusManager.instance.highlightStrategy = prevStrategy;
        });

        final audioService = MockAudioService();
        addTearDown(audioService.dispose);
        var playCount = 0;

        await tester.pumpWidget(
          wrapCard(
            audioService: audioService,
            minimalCoverMode: true,
            onPlay: () => playCount++,
          ),
        );
        await tester.pumpAndSettle();

        expect(find.byType(BackdropFilter), findsNothing);

        final gesture = await tester.createGesture(
          kind: PointerDeviceKind.mouse,
        );
        addTearDown(gesture.removePointer);
        await gesture.addPointer(location: Offset.zero);
        await tester.pump();

        final cardCenter = tester.getCenter(find.byType(MinimalAlbumCard));
        await gesture.moveTo(cardCenter);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 90));

        final fadeInMid = findPlayBackdropFadeTransition(tester);
        expect(fadeInMid.opacity.value, greaterThan(0.0));
        expect(fadeInMid.opacity.value, lessThan(1.0));

        await tester.pumpAndSettle();
        final fadeInDone = findPlayBackdropFadeTransition(tester);
        expect(fadeInDone.opacity.value, equals(1.0));

        await tester.tap(find.byKey(const Key('minimal_card_play_card-1')));
        await tester.pump();
        expect(playCount, equals(1));

        // Exit -> remains mounted while fading out
        await gesture.moveTo(const Offset(5, 5));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 90));

        final fadeOutMid = findPlayBackdropFadeTransition(tester);
        expect(fadeOutMid.opacity.value, greaterThan(0.0));
        expect(fadeOutMid.opacity.value, lessThan(1.0));

        // Rapid re-enter mid-fade-out stays mounted and reaches full opacity cleanly
        await gesture.moveTo(cardCenter);
        await tester.pump();
        await tester.pumpAndSettle();
        expect(findPlayBackdropFadeTransition(tester).opacity.value, equals(1.0));

        // Exit and settle completely -> BackdropFilter is unmounted
        await gesture.moveTo(const Offset(5, 5));
        await tester.pump();
        await tester.pumpAndSettle();

        expect(find.byType(BackdropFilter), findsNothing);
        expect(find.byKey(const Key('minimal_card_play_card-1')), findsNothing);
      },
    );

    testWidgets(
      'mounts BackdropFilter on keyboard focus and unmounts after unfocus fade-out',
      (tester) async {
        final prevStrategy = FocusManager.instance.highlightStrategy;
        FocusManager.instance.highlightStrategy =
            FocusHighlightStrategy.alwaysTraditional;
        addTearDown(() {
          FocusManager.instance.highlightStrategy = prevStrategy;
        });

        final audioService = MockAudioService();
        addTearDown(audioService.dispose);

        await tester.pumpWidget(wrapCard(audioService: audioService));
        await tester.pumpAndSettle();

        expect(find.byType(BackdropFilter), findsNothing);

        await tester.sendKeyEvent(LogicalKeyboardKey.tab);
        await tester.pump();
        await tester.pumpAndSettle();

        expect(findPlayBackdropFadeTransition(tester).opacity.value, equals(1.0));

        FocusManager.instance.primaryFocus?.unfocus();
        await tester.pump();
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 90));

        final midUnfocus = findPlayBackdropFadeTransition(tester);
        expect(midUnfocus.opacity.value, greaterThan(0.0));
        expect(midUnfocus.opacity.value, lessThan(1.0));

        await tester.pumpAndSettle();
        expect(find.byType(BackdropFilter), findsNothing);
      },
    );
  });
}
