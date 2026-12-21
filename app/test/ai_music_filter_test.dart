import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/ai_music_filter_models.dart';
import 'package:lumina_app/models/audio_format.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/recommendation_models.dart';
import 'package:lumina_app/models/stream_source_spec.dart';
import 'package:lumina_app/models/streaming_models.dart';
import 'package:lumina_app/services/ai_music_filter_service.dart';
import 'package:lumina_app/services/recommendation_settings_controller.dart';
import 'package:lumina_app/services/streaming/autoplay_controller.dart';
import 'package:lumina_app/services/streaming/recommendation_provider.dart';
import 'package:lumina_app/ui/common/ai_music_badge.dart';
import 'package:lumina_app/ui/library/library_track_row.dart';
import 'package:lumina_app/ui/settings/ai_music_filter_settings_card.dart';
import 'package:material_ui/material_ui.dart';

class _RealTestHttpOverrides extends HttpOverrides {}

class _MockRadioProvider implements RecommendationProvider {
  final List<TrackMetadata> candidates;
  _MockRadioProvider(this.candidates);

  @override
  String get recommendationProviderId => 'qobuz';

  @override
  ProviderCapabilities get capabilities => const ProviderCapabilities(
    supportsTrackRadio: true,
    supportsPersonalFeed: false,
    supportsIsrcLookup: false,
  );

  @override
  Future<List<FeedSection>> getPersonalizedFeed({
    CancellationToken? cancel,
  }) async => const [];

  @override
  Future<TrackMetadata?> matchTrack(
    TrackMatchQuery query, {
    CancellationToken? cancel,
  }) async => null;

  @override
  Future<RadioPage> getTrackRadio(
    TrackMetadata seed, {
    int limit = 10,
    String? cursor,
    CancellationToken? cancel,
  }) async => RadioPage(tracks: candidates.take(limit).toList());
}

void main() {
  test('normalizes handles, Topic suffixes, and guards short/stop-word inputs', () {
    expect(
      AiBlocklistNormalizer.normalizeYoutubeHandle('@Velvet_Sundown'),
      'velvet_sundown',
    );
    expect(
      AiBlocklistNormalizer.normalizeYoutubeHandle(
        'https://www.youtube.com/@Ｖｅｌｖｅｔ＿Ｓｕｎｄｏｗｎ/videos?si=abc',
      ),
      'velvet_sundown',
    );
    expect(
      AiBlocklistNormalizer.normalizeArtistName('Velvet Sundown - Topic'),
      'velvet sundown',
    );
    expect(
      AiBlocklistNormalizer.normalizeYoutubeChannelId(
        'https://www.youtube.com/channel/UC1234567890abcdefghij12',
      ),
      'uc1234567890abcdefghij12',
    );

    // Anti-false-positive minimum length & stop-word checks.
    expect(AiBlocklistNormalizer.normalizeArtistName('AI'), isNull);
    expect(AiBlocklistNormalizer.normalizeArtistName('DJ'), isNull);
    expect(AiBlocklistNormalizer.normalizeArtistName('Jo'), isNull);
    expect(AiBlocklistNormalizer.normalizeArtistName('愛'), isNull);
    expect(AiBlocklistNormalizer.normalizeArtistName('人工'), '人工');
    expect(AiBlocklistNormalizer.normalizeArtistName('Various Artists'), isNull);
    expect(AiBlocklistNormalizer.normalizeYoutubeHandle('@ai'), isNull);
    expect(AiBlocklistNormalizer.normalizeYoutubeHandle('@xyz'), isNull);
    expect(AiBlocklistNormalizer.normalizeYoutubeHandle('@music'), isNull);
  });

  test('parses Soul Over AI & AiSList payloads and matches accurately', () {
    const soulJson = '''
    [
      {
        "name": "The Velvet Sundown",
        "aliases": ["Velvet Sundown"],
        "sources": ["https://youtube.com/@VelvetSundownOfficial"]
      },
      {
        "name": "AI",
        "spotifyId": "ignored"
      }
    ]
    ''';

    const aisListTxt = '''
    # AiSList comment line
    // another comment
    @xyz
    @ai
    UCabcdef0123456789abcdef
    https://www.youtube.com/@SynthSlopChannel/videos
    barehandle123,extra_col
    ''';

    final soulSnap = AiBlocklistSnapshot.parseSoulOverAiJson(soulJson);
    final aisSnap = AiBlocklistSnapshot.parseAiSListPayload(aisListTxt);
    final merged = soulSnap.merge(aisSnap);

    // Short false-positive entries were rejected at parse time.
    expect(merged.matchArtist('AI'), isNull);
    expect(merged.matchArtist('DJ'), isNull);
    expect(merged.matchArtist('xyz'), isNull);
    expect(merged.matchArtist('A'), isNull);

    // Valid artist / handle / channel ID matches work across variants.
    final m1 = merged.matchArtist('The Velvet Sundown - Topic');
    expect(m1?.reason, AiMatchReason.soulOverAiArtist);

    final m2 = merged.matchArtist('Featured Artist feat. Velvet Sundown');
    expect(m2?.reason, AiMatchReason.soulOverAiArtist);

    final m3 = merged.matchArtist('Synth Slop Channel');
    expect(m3?.reason, AiMatchReason.aiSListHandle);

    final m4 = merged.matchArtist(
      'Some Random Display Name',
      artistId: 'UCABCDEF0123456789ABCDEF',
    );
    expect(m4?.reason, AiMatchReason.aiSListChannelId);

    final m5 = merged.matchArtist('@barehandle123');
    expect(m5?.reason, AiMatchReason.aiSListHandle);
  });

  test('enforces strict response byte limit (<= cap), timeout, and disk cache', () async {
    await HttpOverrides.runWithHttpOverrides(() async {
      final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
      addTearDown(() => server.close(force: true));

      server.listen((HttpRequest req) async {
        if (req.uri.path == '/small.json') {
          req.response.statusCode = 200;
          req.response.write('[{"name":"Fake Band Alpha"}]');
          await req.response.close();
        } else if (req.uri.path == '/small.txt') {
          req.response.statusCode = 200;
          req.response.write('@synthetic_channel_99');
          await req.response.close();
        } else if (req.uri.path == '/oversized-header') {
          req.response.statusCode = 200;
          final payload = List<int>.filled(4096, 65);
          req.response.contentLength = payload.length;
          req.response.add(payload);
          await req.response.close();
        } else if (req.uri.path == '/oversized-chunked') {
          req.response.statusCode = 200;
          req.response.add(List<int>.filled(2048, 66));
          await req.response.flush();
          req.response.add(List<int>.filled(2048, 67));
          await req.response.close();
        } else if (req.uri.path == '/slow') {
          await Future<void>.delayed(const Duration(milliseconds: 300));
          req.response.statusCode = 200;
          req.response.write('[]');
          await req.response.close();
        } else {
          req.response.statusCode = 404;
          await req.response.close();
        }
      });

      final base = 'http://127.0.0.1:${server.port}';
      await expectLater(
        AiMusicFilterService.fetchTextBounded(
          Uri.parse('$base/oversized-header'),
          maxBytes: 1024,
        ),
        throwsA(
          isA<AiFilterFetchException>().having(
            (e) => e.message,
            'message',
            contains('exceeds 1024 byte limit'),
          ),
        ),
      );
      await expectLater(
        AiMusicFilterService.fetchTextBounded(
          Uri.parse('$base/oversized-chunked'),
          maxBytes: 1024,
        ),
        throwsA(
          isA<AiFilterFetchException>().having(
            (e) => e.message,
            'message',
            contains('exceeded 1024 byte limit'),
          ),
        ),
      );
      await expectLater(
        AiMusicFilterService.fetchTextBounded(
          Uri.parse('$base/slow'),
          timeout: const Duration(milliseconds: 50),
        ),
        throwsA(
          isA<AiFilterFetchException>().having(
            (e) => e.message,
            'message',
            contains('Timed out'),
          ),
        ),
      );

      final tmp = await Directory.systemTemp.createTemp('lumina_ai_filter_');
      addTearDown(() {
        if (tmp.existsSync()) tmp.deleteSync(recursive: true);
      });
      final cacheFile = File('${tmp.path}${Platform.pathSeparator}cache.json');
      final recSettings = RecommendationSettingsController(
        prefsFileOverride: File('${tmp.path}${Platform.pathSeparator}rec.json'),
      );
      final svc = AiMusicFilterService(
        settings: recSettings,
        soulOverAiUri: Uri.parse('$base/small.json'),
        aiSListUri: Uri.parse('$base/small.txt'),
        cacheFileOverride: cacheFile,
        autoRefreshNetwork: true,
      );
      await svc.initialize();
      expect(svc.matchArtist('Fake Band Alpha'), isNotNull);
      expect(svc.matchArtist('@synthetic_channel_99'), isNotNull);
      expect(cacheFile.existsSync(), isTrue);
      svc.dispose();

      // Verify cold reload reads cached blocklist without hitting network.
      final svcFromCache = AiMusicFilterService(
        settings: recSettings,
        soulOverAiUri: Uri.parse('$base/404'),
        aiSListUri: Uri.parse('$base/404'),
        cacheFileOverride: cacheFile,
        autoRefreshNetwork: false,
      );
      await svcFromCache.initialize();
      expect(svcFromCache.matchArtist('Fake Band Alpha'), isNotNull);
      expect(svcFromCache.matchArtist('@synthetic_channel_99'), isNotNull);
      svcFromCache.dispose();
      recSettings.dispose();
    }, _RealTestHttpOverrides());
  });

  test('AutoplayController skips AI tracks when enabled and prunes existing autoQueue', () async {
    final settings = RecommendationSettingsController();
    await settings.setFilterAiMusicEnabled(false);
    final aiFilter = AiMusicFilterService(settings: settings);
    aiFilter.seedSnapshot(
      AiBlocklistSnapshot.parseSoulOverAiJson(
        jsonEncode([
          {'name': 'Bot Band'},
        ]),
      ),
    );

    const humanTrack = TrackMetadata(
      providerId: 'qobuz',
      trackId: 't_human',
      title: 'Real Song',
      artist: 'Real Artist',
      durationMs: 200000,
    );
    const aiTrack = TrackMetadata(
      providerId: 'qobuz',
      trackId: 't_ai',
      title: 'Slop Song',
      artist: 'Bot Band',
      durationMs: 200000,
    );

    final radio = _MockRadioProvider([aiTrack, humanTrack]);
    final autoplay = AutoplayController(
      providerLookup: (_) => radio,
      settings: settings,
      aiMusicFilter: aiFilter,
      isAuthRequiredLookup: (_) => false,
      authStateLookup: (_) => StreamingAuthState.connected,
      refillTriggerRemaining: 2,
      refillTargetCount: 5,
    );

    const seed = TrackInfo(
      id: 'qobuz:seed1',
      title: 'Seed Track',
      artist: 'Seed Artist',
      album: 'Seed Album',
      duration: Duration(minutes: 3),
      format: AudioFormat(
        codec: AudioCodec.flac,
        sampleRateHz: 44100,
        bitDepth: 16,
        channels: 2,
      ),
      providerName: 'Qobuz',
    );

    autoplay.consumeTransitionedTrack(seed);
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(
      autoplay.autoQueue.map((t) => t.title),
      containsAll(['Slop Song', 'Real Song']),
    );

    // Enabling filter prunes Bot Band from existing autoQueue and future refills.
    await settings.setFilterAiMusicEnabled(true);
    await Future<void>.delayed(const Duration(milliseconds: 20));
    expect(autoplay.autoQueue.any((t) => t.artist == 'Bot Band'), isFalse);
    expect(autoplay.autoQueue.any((t) => t.artist == 'Real Artist'), isTrue);

    autoplay.dispose();
    aiFilter.dispose();
    settings.dispose();
  });

  testWidgets('AiMusicFilterSettingsCard and LibraryTrackRow AI badge respond to toggles', (
    tester,
  ) async {
    final settings = RecommendationSettingsController();
    final filterSvc = AiMusicFilterService(settings: settings);
    filterSvc.seedSnapshot(
      AiBlocklistSnapshot.parseSoulOverAiJson(
        jsonEncode([
          {'name': 'Velvet Sundown'},
        ]),
      ),
    );
    const aiTrack = TrackInfo(
      id: 'ytm:ai1',
      title: 'Dust on the Wind',
      artist: 'Velvet Sundown',
      album: 'Synthetic Skies',
      duration: Duration(minutes: 3),
      format: AudioFormat(
        codec: AudioCodec.opus,
        sampleRateHz: 48000,
        bitDepth: 16,
        channels: 2,
      ),
    );

    await tester.pumpWidget(
      MaterialApp(
        theme: ThemeData.dark(),
        home: AiMusicFilterScope(
          notifier: filterSvc,
          child: Scaffold(
            body: Column(
              children: [
                AiMusicFilterSettingsCard(
                  recommendationSettings: settings,
                  aiFilterService: filterSvc,
                ),
                LibraryTrackRow(
                  track: aiTrack,
                  isPlayingTrack: false,
                  multiSelectMode: false,
                  isSelected: false,
                  onTap: () {},
                  onToggleSelect: () {},
                  onPlay: () {},
                  onAddToQueue: () {},
                ),
              ],
            ),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    expect(find.byKey(const Key('ai_suspected_badge_ytm:ai1')), findsOneWidget);
    expect(find.byKey(const Key('switch_filter_ai_music')), findsOneWidget);

    await tester.tap(find.byKey(const Key('switch_filter_ai_music')));
    await tester.pumpAndSettle();
    expect(settings.filterAiMusicEnabled, isTrue);

    await tester.tap(find.byKey(const Key('switch_show_ai_music_badge')));
    await tester.pumpAndSettle();
    expect(settings.showAiMusicBadge, isFalse);
    expect(find.byKey(const Key('ai_suspected_badge_ytm:ai1')), findsNothing);

    filterSvc.dispose();
    settings.dispose();
  });
}
