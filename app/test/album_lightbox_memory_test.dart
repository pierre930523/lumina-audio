import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/main.dart';
import 'package:lumina_app/models/studio_models.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/ui/albums/album_asset_gallery_lightbox.dart';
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

class _CountingLightboxAudioService extends MockAudioService {
  final List<String> requestedAssetIds = <String>[];
  final Map<String, Completer<Uint8List?>> pendingByAssetId =
      <String, Completer<Uint8List?>>{};

  @override
  Future<Uint8List?> readAlbumAssetBytes(String assetId) {
    requestedAssetIds.add(assetId);
    final pending = pendingByAssetId[assetId];
    if (pending != null) {
      return pending.future;
    }
    return super.readAlbumAssetBytes(assetId);
  }
}

List<AlbumAssetRecord> _buildImages(int count) {
  return List<AlbumAssetRecord>.generate(
    count,
    (i) => AlbumAssetRecord(
      id: 'asset-$i',
      albumVersionId: 'ver-lightbox-mem',
      assetKind: AlbumAssetKind.image,
      sourceKind: AlbumAssetSourceKind.file,
      role: i == 0 ? AlbumAssetRole.front : AlbumAssetRole.other,
      mimeType: 'image/png',
      width: 2400,
      height: 2400,
      fileSize: 1024000,
      displayName: 'page_$i.png',
      sortOrder: i,
    ),
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  tearDown(() {
    PaintingBinding.instance.imageCache.clear();
    PaintingBinding.instance.imageCache.clearLiveImages();
  });

  group('AlbumAssetGalleryLightbox memory optimizations', () {
    Future<int?> pumpLightboxAndReadThumbWidth(
      WidgetTester tester, {
      required double dpr,
      double uiScale = 1.0,
      bool scaleAppliedToMediaQuery = false,
    }) async {
      tester.view.physicalSize = Size(1280 * dpr, 900 * dpr);
      tester.view.devicePixelRatio = dpr;
      addTearDown(tester.view.reset);

      final images = _buildImages(2);
      final svc = _CountingLightboxAudioService();
      svc.setMockAlbumAssets(
        'ver-lightbox-mem',
        images,
        bytesByAssetId: {
          for (final img in images) img.id: _tinyPngBytes,
        },
      );
      addTearDown(svc.dispose);

      await tester.pumpWidget(
        UiScaleScope(
          scale: uiScale,
          scaleAppliedToMediaQuery: scaleAppliedToMediaQuery,
          child: MaterialApp(
            theme: LuminaTokens.buildDarkTheme(),
            home: Scaffold(
              body: AlbumAssetGalleryLightbox(
                audioService: svc,
                images: images,
                initialIndex: 0,
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      final viewportImage = tester.widget<Image>(
        find.descendant(
          of: find.byKey(const Key('lightbox_interactive_viewer_asset-0')),
          matching: find.byType(Image),
        ),
      );
      expect(viewportImage.image, isA<MemoryImage>());
      expect(viewportImage.image, isNot(isA<ResizeImage>()));

      final thumbImage = tester.widget<Image>(
        find.descendant(
          of: find.byKey(const Key('lightbox_thumb_0')),
          matching: find.byType(Image),
        ),
      );
      expect(thumbImage.image, isA<ResizeImage>());
      return (thumbImage.image as ResizeImage).width;
    }

    testWidgets(
      'thumbnail strip computes ResizeImage cacheWidth from 56px, DPR, UiScaleScope and caps at 256',
      (tester) async {
        expect(
          await pumpLightboxAndReadThumbWidth(tester, dpr: 1.0),
          equals(56),
        );
        expect(
          await pumpLightboxAndReadThumbWidth(tester, dpr: 2.0),
          equals(112),
        );
        expect(
          await pumpLightboxAndReadThumbWidth(
            tester,
            dpr: 2.0,
            uiScale: 1.5,
          ),
          equals(168),
        );
        expect(
          await pumpLightboxAndReadThumbWidth(
            tester,
            dpr: 2.0,
            uiScale: 1.5,
            scaleAppliedToMediaQuery: true,
          ),
          equals(112),
        );
        expect(
          await pumpLightboxAndReadThumbWidth(
            tester,
            dpr: 4.0,
            uiScale: 2.0,
          ),
          equals(256),
        );
      },
    );

    testWidgets(
      'bounded LRU byte cache preloads only active window, evicts older images, and retains adjacent hits',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final images = _buildImages(12);
        final svc = _CountingLightboxAudioService();
        svc.setMockAlbumAssets(
          'ver-lightbox-mem',
          images,
          bytesByAssetId: {
            for (final img in images) img.id: _tinyPngBytes,
          },
        );
        addTearDown(svc.dispose);

        await tester.pumpWidget(
          MaterialApp(
            theme: LuminaTokens.buildDarkTheme(),
            home: Scaffold(
              body: AlbumAssetGalleryLightbox(
                audioService: svc,
                images: images,
                initialIndex: 0,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        expect(svc.requestedAssetIds.length, lessThanOrEqualTo(5));
        expect(svc.requestedAssetIds.toSet(), containsAll({'asset-0', 'asset-1', 'asset-11'}));

        for (var step = 0; step < 7; step++) {
          await tester.tap(find.byKey(const Key('btn_lightbox_next')));
          await tester.pumpAndSettle();
        }
        expect(find.text('8 / 12'), findsOneWidget);

        // Stepping back to adjacent cached asset-6 and back to asset-7 must hit cache.
        final callsBeforeAdjacent = svc.requestedAssetIds.length;
        await tester.tap(find.byKey(const Key('btn_lightbox_prev')));
        await tester.pumpAndSettle();
        expect(find.text('7 / 12'), findsOneWidget);
        await tester.tap(find.byKey(const Key('btn_lightbox_next')));
        await tester.pumpAndSettle();
        expect(find.text('8 / 12'), findsOneWidget);
        expect(svc.requestedAssetIds.length, equals(callsBeforeAdjacent));

        // Navigating back to evicted asset-0 via thumbnail triggers a fresh fetch.
        final callsBeforeRevisit0 = svc.requestedAssetIds.length;
        await tester.tap(find.byKey(const Key('lightbox_thumb_0')));
        await tester.pumpAndSettle();
        expect(find.text('1 / 12'), findsOneWidget);
        expect(
          svc.requestedAssetIds.sublist(callsBeforeRevisit0),
          contains('asset-0'),
        );
      },
    );

    testWidgets(
      'disposing lightbox while async readAlbumAssetBytes is pending completes cleanly',
      (tester) async {
        tester.view.physicalSize = const Size(1280, 900);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);

        final images = _buildImages(3);
        final svc = _CountingLightboxAudioService();
        final pending = Completer<Uint8List?>();
        svc.pendingByAssetId['asset-0'] = pending;
        svc.setMockAlbumAssets(
          'ver-lightbox-mem',
          images,
          bytesByAssetId: {
            for (final img in images) img.id: _tinyPngBytes,
          },
        );
        addTearDown(svc.dispose);

        await tester.pumpWidget(
          MaterialApp(
            theme: LuminaTokens.buildDarkTheme(),
            home: Scaffold(
              body: AlbumAssetGalleryLightbox(
                audioService: svc,
                images: images,
                initialIndex: 0,
              ),
            ),
          ),
        );
        await tester.pump();

        // Dispose the lightbox before asset-0 finishes loading.
        await tester.pumpWidget(const SizedBox.shrink());
        await tester.pump();

        pending.complete(_tinyPngBytes);
        await tester.pumpAndSettle();

        expect(tester.takeException(), isNull);
      },
    );
  });
}
