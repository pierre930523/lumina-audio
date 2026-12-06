import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/main.dart';
import 'package:lumina_app/models/audio_format.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/studio_models.dart';
import 'package:lumina_app/services/library_index_cache.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/ui/albums/album_detail_page.dart';
import 'package:lumina_app/ui/artists/artist_detail_page.dart';
import 'package:lumina_app/ui/theme/lumina_tokens.dart';
import 'package:material_ui/material_ui.dart';

final Uint8List _tinyPngBytes = Uint8List.fromList(const <int>[
  0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
  0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
  0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00,
  0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
  0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
  0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
]);

class _HeroTestAudioService extends MockAudioService {
  List<CanonicalAlbumSummary> customAlbums = const [];
  List<TrackInfo> customTracks = const [];

  @override
  List<TrackInfo> get queue =>
      customTracks.isNotEmpty ? customTracks : super.queue;

  @override
  Future<List<CanonicalAlbumSummary>> getAlbums({
    int limit = 100,
    bool includeHidden = false,
  }) async {
    if (customAlbums.isNotEmpty) return customAlbums.take(limit).toList();
    return super.getAlbums(limit: limit, includeHidden: includeHidden);
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  late Directory tempDir;
  late String coverFilePath;

  setUp(() async {
    tempDir = await Directory.systemTemp.createTemp('hero_decode_width_test_');
    final file = File('${tempDir.path}${Platform.pathSeparator}cover.png')
      ..writeAsBytesSync(_tinyPngBytes);
    coverFilePath = file.path;
  });

  tearDown(() {
    PaintingBinding.instance.imageCache.clear();
    PaintingBinding.instance.imageCache.clearLiveImages();
    if (tempDir.existsSync()) {
      try {
        tempDir.deleteSync(recursive: true);
      } catch (_) {}
    }
  });

  Image findDescendantImage(WidgetTester tester, Key containerKey) {
    final finder = find.descendant(
      of: find.byKey(containerKey),
      matching: find.byType(Image),
    );
    expect(finder, findsOneWidget);
    return tester.widget<Image>(finder);
  }

  group('AlbumDetailPage & ArtistDetailPage Hero decode width', () {
    Future<int?> pumpAlbumHeroAndReadWidth(
      WidgetTester tester, {
      required Size physicalSize,
      required double dpr,
      double uiScale = 1.0,
      bool scaleAppliedToMediaQuery = false,
    }) async {
      tester.view.physicalSize = physicalSize;
      tester.view.devicePixelRatio = dpr;
      addTearDown(tester.view.reset);

      final svc = _HeroTestAudioService();
      svc.seedAlbumGroups(<CanonicalAlbumDetail>[
        const CanonicalAlbumDetail(
          id: 'alb-hero-1',
          title: 'Hero Album',
          artistName: 'Hero Artist',
          releaseYear: 2025,
          primaryVersionId: 'ver-1',
          versions: <AlbumVersionInfo>[
            AlbumVersionInfo(
              id: 'ver-1',
              provider: 'local',
              externalAlbumId: 'ext-ver-1',
              codec: 'FLAC',
              sampleRateHz: 96000,
              bitDepth: 24,
              editionLabel: '',
              isPrimary: true,
              tracks: <AlbumVersionTrackInfo>[
                AlbumVersionTrackInfo(
                  id: 'trk-1',
                  title: 'Track 1',
                  discNumber: 1,
                  trackNumber: 1,
                  durationMs: 180000,
                  codec: 'FLAC',
                  sampleRateHz: 96000,
                  bitDepth: 24,
                  externalTrackId: '/music/t1.flac',
                ),
              ],
            ),
          ],
        ),
      ]);
      addTearDown(svc.dispose);

      final cache = LibraryIndexCache()
        ..setArtworkPathSync('alb-hero-1', coverFilePath, notify: false);
      addTearDown(cache.dispose);

      await tester.pumpWidget(
        MaterialApp(
          theme: LuminaTokens.buildDarkTheme(),
          home: UiScaleScope(
            scale: uiScale,
            scaleAppliedToMediaQuery: scaleAppliedToMediaQuery,
            child: Scaffold(
              body: AlbumDetailPage(
                albumId: 'alb-hero-1',
                audioService: svc,
                libraryCache: cache,
                showInlineBackButton: false,
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      final img = findDescendantImage(tester, const Key('album_cover_view'));
      expect(img.image, isA<ResizeImage>());
      return (img.image as ResizeImage).width;
    }

    Future<int?> pumpArtistHeroAndReadWidth(
      WidgetTester tester, {
      required Size physicalSize,
      required double dpr,
      double uiScale = 1.0,
      bool scaleAppliedToMediaQuery = false,
    }) async {
      tester.view.physicalSize = physicalSize;
      tester.view.devicePixelRatio = dpr;
      addTearDown(tester.view.reset);

      const track = TrackInfo(
        id: 'art-trk-1',
        title: 'Piece 1',
        artist: 'Hero Artist',
        album: 'Hero Album',
        duration: Duration(minutes: 4),
        format: AudioFormat(
          codec: AudioCodec.flac,
          sampleRateHz: 44100,
          bitDepth: 16,
          channels: 2,
        ),
      );
      const album = CanonicalAlbumSummary(
        id: 'art-alb-1',
        title: 'Hero Album',
        artist: 'Hero Artist',
        year: 2025,
      );

      final svc = _HeroTestAudioService()
        ..customTracks = const [track]
        ..customAlbums = const [album];
      addTearDown(svc.dispose);

      final cache = LibraryIndexCache()
        ..seedSync(albums: const [album], tracks: const [track])
        ..setArtworkPathSync('art-alb-1', coverFilePath, notify: false);
      addTearDown(cache.dispose);

      await tester.pumpWidget(
        MaterialApp(
          theme: LuminaTokens.buildDarkTheme(),
          home: UiScaleScope(
            scale: uiScale,
            scaleAppliedToMediaQuery: scaleAppliedToMediaQuery,
            child: Scaffold(
              body: ArtistDetailPage(
                artistName: 'Hero Artist',
                audioService: svc,
                libraryCache: cache,
                useAlbumArtworkAsAvatar: true,
                showInlineBackButton: false,
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      final img = findDescendantImage(tester, const Key('artist_hero_avatar'));
      expect(img.image, isA<ResizeImage>());
      return (img.image as ResizeImage).width;
    }

    testWidgets(
      'AlbumDetailPage hero computes ResizeImage width from display size, DPR, UiScaleScope and caps at 1200',
      (tester) async {
        expect(
          await pumpAlbumHeroAndReadWidth(
            tester,
            physicalSize: const Size(1280, 800),
            dpr: 1.0,
          ),
          equals(200),
        );
        expect(
          await pumpAlbumHeroAndReadWidth(
            tester,
            physicalSize: const Size(1920, 1080),
            dpr: 2.0,
            uiScale: 1.5,
          ),
          equals(600),
        );
        expect(
          await pumpAlbumHeroAndReadWidth(
            tester,
            physicalSize: const Size(1500, 900),
            dpr: 1.5,
            uiScale: 1.5,
            scaleAppliedToMediaQuery: true,
          ),
          equals(300),
        );
        expect(
          await pumpAlbumHeroAndReadWidth(
            tester,
            physicalSize: const Size(4000, 2400),
            dpr: 4.0,
            uiScale: 2.0,
          ),
          equals(1200),
        );
      },
    );

    testWidgets(
      'ArtistDetailPage hero computes ResizeImage width from display size, DPR, UiScaleScope and caps at 1200',
      (tester) async {
        expect(
          await pumpArtistHeroAndReadWidth(
            tester,
            physicalSize: const Size(1400, 900),
            dpr: 1.0,
          ),
          equals(156),
        );
        expect(
          await pumpArtistHeroAndReadWidth(
            tester,
            physicalSize: const Size(1400, 900),
            dpr: 2.0,
            uiScale: 1.5,
          ),
          equals(468),
        );
        expect(
          await pumpArtistHeroAndReadWidth(
            tester,
            physicalSize: const Size(4000, 2400),
            dpr: 5.0,
            uiScale: 2.0,
          ),
          equals(1200),
        );
      },
    );

    testWidgets(
      'AlbumAssetGalleryLightbox still renders full-resolution MemoryImage without ResizeImage',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        const asset = AlbumAssetRecord(
          id: 'asset-full-1',
          albumVersionId: 'ver-gallery',
          assetKind: AlbumAssetKind.image,
          sourceKind: AlbumAssetSourceKind.file,
          role: AlbumAssetRole.front,
          mimeType: 'image/png',
          width: 4000,
          height: 4000,
          fileSize: 8000000,
          displayName: 'front.png',
          sortOrder: 0,
        );

        final svc = _HeroTestAudioService();
        svc.seedAlbumGroups(<CanonicalAlbumDetail>[
          const CanonicalAlbumDetail(
            id: 'alb-gallery-full',
            title: 'Gallery Album',
            artistName: 'Hero Artist',
            releaseYear: 2025,
            primaryVersionId: 'ver-gallery',
            versions: <AlbumVersionInfo>[
              AlbumVersionInfo(
                id: 'ver-gallery',
                provider: 'local',
                externalAlbumId: 'ext-ver-gallery',
                codec: 'FLAC',
                sampleRateHz: 96000,
                bitDepth: 24,
                editionLabel: '',
                isPrimary: true,
                tracks: <AlbumVersionTrackInfo>[
                  AlbumVersionTrackInfo(
                    id: 'trk-gal-1',
                    title: 'Track 1',
                    discNumber: 1,
                    trackNumber: 1,
                    durationMs: 180000,
                    codec: 'FLAC',
                    sampleRateHz: 96000,
                    bitDepth: 24,
                    externalTrackId: '/music/gal1.flac',
                  ),
                ],
              ),
            ],
          ),
        ]);
        svc.setMockAlbumAssets(
          'ver-gallery',
          const [asset],
          bytesByAssetId: {'asset-full-1': _tinyPngBytes},
        );
        addTearDown(svc.dispose);

        final cache = LibraryIndexCache()
          ..setArtworkPathSync('alb-gallery-full', coverFilePath, notify: false);
        addTearDown(cache.dispose);

        await tester.pumpWidget(
          MaterialApp(
            theme: LuminaTokens.buildDarkTheme(),
            home: Scaffold(
              body: AlbumDetailPage(
                albumId: 'alb-gallery-full',
                audioService: svc,
                libraryCache: cache,
                showInlineBackButton: false,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final heroImg = findDescendantImage(
          tester,
          const Key('album_cover_view'),
        );
        expect(heroImg.image, isA<ResizeImage>());
        expect((heroImg.image as ResizeImage).width, equals(200));

        await tester.tap(find.byKey(const Key('album_cover_view')));
        await tester.pumpAndSettle();

        final lightboxImg = findDescendantImage(
          tester,
          const Key('lightbox_interactive_viewer_asset-full-1'),
        );
        expect(lightboxImg.image, isA<MemoryImage>());
        expect(lightboxImg.image, isNot(isA<ResizeImage>()));

        await tester.sendKeyEvent(LogicalKeyboardKey.escape);
        await tester.pumpAndSettle();
      },
    );
  });
}
