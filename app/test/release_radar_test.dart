import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/ai_music_filter_models.dart';
import 'package:lumina_app/models/release_radar_models.dart';
import 'package:lumina_app/services/ai_music_filter_service.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/recommendation_settings_controller.dart';
import 'package:lumina_app/services/release_radar_service.dart';
import 'package:lumina_app/ui/common/frosted_glass_container.dart';
import 'package:lumina_app/ui/home/release_radar_view.dart';
import 'package:lumina_app/ui/home/widgets/release_radar_strip.dart';
import 'package:material_ui/material_ui.dart';

void main() {
  test('parses release dates, deduplicates, sorts descending, and buckets recency', () {
    final dFull = ReleaseRadarAggregator.parseReleaseDate('2026-12-08');
    expect(dFull?.date, DateTime.utc(2026, 12, 8));
    expect(dFull?.isExact, isTrue);

    final dYear = ReleaseRadarAggregator.parseReleaseDate('2026');
    expect(dYear?.date, DateTime.utc(2026, 1, 1));
    expect(dYear?.isExact, isFalse);

    final items = [
      ReleaseRadarItem(
        id: 'old_single',
        title: 'Early Signal',
        artist: 'Tycho',
        kind: ReleaseKind.single,
        releaseDate: DateTime.utc(2026, 10, 15),
      ),
      ReleaseRadarItem(
        id: 'dup_inexact',
        title: 'Neon Horizon',
        artist: 'Bonobo',
        kind: ReleaseKind.album,
        releaseDate: DateTime.utc(2026, 12, 1),
        isExactDate: false,
      ),
      ReleaseRadarItem(
        id: 'newest_ep',
        title: 'Neon Horizon',
        artist: 'Bonobo',
        kind: ReleaseKind.ep,
        releaseDate: DateTime.utc(2026, 12, 9),
        isExactDate: true,
        coverUrl: 'https://cdn.example.com/neon.jpg',
      ),
      ReleaseRadarItem(
        id: 'mid_album',
        title: 'Winter Echoes',
        artist: 'Nils Frahm',
        kind: ReleaseKind.album,
        releaseDate: DateTime.utc(2026, 11, 20),
      ),
      ReleaseRadarItem(
        id: 'too_old',
        title: 'Ancient Tracks',
        artist: 'Older Artist',
        kind: ReleaseKind.album,
        releaseDate: DateTime.utc(2025, 1, 1),
      ),
    ];

    final sorted = ReleaseRadarAggregator.sortAndDeduplicate(items);
    // Dedup kept exact-date Neon Horizon over inexact duplicate.
    expect(sorted.length, 4);
    expect(sorted.map((e) => e.id).toList(), [
      'newest_ep',
      'mid_album',
      'old_single',
      'too_old',
    ]);
    expect(sorted.first.coverUrl, 'https://cdn.example.com/neon.jpg');

    final buckets = ReleaseRadarAggregator.partitionByRecency(
      sorted,
      now: DateTime.utc(2026, 12, 10),
    );
    expect(buckets.thisWeek.map((e) => e.id), ['newest_ep']);
    expect(buckets.recent.map((e) => e.id), ['mid_album', 'old_single']);
  });

  test('ReleaseRadarService aggregates followed artists, persists cache, and excludes AI artists when enabled', () async {
    final tmp = await Directory.systemTemp.createTemp('lumina_radar_');
    addTearDown(() {
      if (tmp.existsSync()) tmp.deleteSync(recursive: true);
    });
    final cacheFile = File('${tmp.path}${Platform.pathSeparator}radar.json');
    final audio = MockAudioService();
    final recSettings = RecommendationSettingsController();
    final aiFilter = AiMusicFilterService(settings: recSettings);
    aiFilter.seedSnapshot(
      AiBlocklistSnapshot.parseSoulOverAiJson(
        jsonEncode([
          {'name': 'AI Slop Band'},
        ]),
      ),
    );

    final radar = ReleaseRadarService(
      audioService: audio,
      aiMusicFilter: aiFilter,
      cacheFileOverride: cacheFile,
      clock: () => DateTime.utc(2026, 12, 10),
      remoteArtistFetcher: (artist, {cancel}) async {
        if (artist == 'tycho') {
          return [
            ReleaseRadarItem(
              id: 'deezer:9001',
              title: 'Solar Wind',
              artist: 'Tycho',
              kind: ReleaseKind.single,
              releaseDate: DateTime.utc(2026, 12, 7),
              providerKind: 'deezer',
              streamingAlbumId: '9001',
            ),
          ];
        }
        if (artist == 'ai slop band') {
          return [
            ReleaseRadarItem(
              id: 'deezer:9002',
              title: 'Synthetic Album',
              artist: 'AI Slop Band',
              kind: ReleaseKind.album,
              releaseDate: DateTime.utc(2026, 12, 8),
              providerKind: 'deezer',
              streamingAlbumId: '9002',
            ),
          ];
        }
        return const [];
      },
    );

    radar.followArtist('Tycho');
    radar.followArtist('AI Slop Band');
    await radar.refresh(forceRemote: true);

    expect(radar.thisWeekReleases.length, 2);
    expect(cacheFile.existsSync(), isTrue);

    // Turning AI filter ON hides AI Slop Band's release from Release Radar too.
    await recSettings.setFilterAiMusicEnabled(true);
    expect(radar.thisWeekReleases.length, 1);
    expect(radar.thisWeekReleases.first.artist, 'Tycho');

    radar.dispose();
    aiFilter.dispose();
    recSettings.dispose();
    audio.dispose();
  });

  testWidgets('ReleaseRadarStrip and ReleaseRadarView render Liquid Glass cards and filters cleanly', (
    tester,
  ) async {
    final audio = MockAudioService();
    final radar = ReleaseRadarService(
      audioService: audio,
      clock: () => DateTime.utc(2026, 12, 10),
    );
    radar.seedReleasesForTest([
      ReleaseRadarItem(
        id: 'rel_week_single',
        title: 'Fresh Single',
        artist: 'Artist A',
        kind: ReleaseKind.single,
        releaseDate: DateTime.utc(2026, 12, 8),
        providerKind: 'qobuz',
        streamingAlbumId: 'a1',
      ),
      ReleaseRadarItem(
        id: 'rel_recent_ep',
        title: 'Autumn EP',
        artist: 'Artist B',
        kind: ReleaseKind.ep,
        releaseDate: DateTime.utc(2026, 11, 10),
        providerKind: 'local',
        localAlbumId: 'loc_1',
      ),
    ]);

    var openedAll = false;
    String? openedLocal;

    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData.dark(),
        home: Scaffold(
          body: SingleChildScrollView(
            child: Column(
              children: [
                ReleaseRadarStrip(
                  service: radar,
                  audioService: audio,
                  onOpenAll: () => openedAll = true,
                  onOpenLocalAlbum: (id) => openedLocal = id,
                ),
                SizedBox(
                  height: 520,
                  child: ReleaseRadarView(
                    service: radar,
                    audioService: audio,
                    onOpenLocalAlbum: (id) => openedLocal = id,
                  ),
                ),
              ],
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.byType(FrostedGlassContainer), findsWidgets);
    expect(find.byKey(const Key('home_release_radar_strip')), findsOneWidget);
    expect(find.byKey(const Key('release_radar_view')), findsOneWidget);
    expect(
      find.byKey(const Key('release_radar_section_this_week')),
      findsOneWidget,
    );
    expect(
      find.byKey(const Key('release_radar_section_recent')),
      findsOneWidget,
    );

    // Filter to EP only -> thisWeek single hidden, recent EP remains.
    await tester.tap(find.byKey(const Key('chip_radar_kind_ep')));
    await tester.pumpAndSettle();
    expect(
      find.byKey(const Key('release_radar_section_this_week')),
      findsNothing,
    );
    expect(
      find.byKey(const Key('release_radar_section_recent')),
      findsOneWidget,
    );

    await tester.tap(find.byKey(const Key('release_radar_card_rel_recent_ep')));
    await tester.pumpAndSettle();
    expect(openedLocal, 'loc_1');

    await tester.tap(find.byKey(const Key('btn_open_release_radar')));
    await tester.pumpAndSettle();
    expect(openedAll, isTrue);

    radar.dispose();
    audio.dispose();
  });
}
