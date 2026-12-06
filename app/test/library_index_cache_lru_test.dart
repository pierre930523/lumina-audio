import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/studio_models.dart';
import 'package:lumina_app/services/library_index_cache.dart';
import 'package:lumina_app/services/mock_audio_service.dart';

class _LruCountingAudioService extends MockAudioService {
  final List<String> albumDetailRequests = <String>[];
  final List<String> artworkRequests = <String>[];
  final Map<String, CanonicalAlbumDetail> detailsById =
      <String, CanonicalAlbumDetail>{};
  final Map<String, String> artworkById = <String, String>{};

  @override
  Future<CanonicalAlbumDetail?> getAlbumDetailFiltered(
    String albumId, {
    bool includeHidden = false,
  }) async {
    albumDetailRequests.add(albumId);
    return detailsById[albumId];
  }

  @override
  Future<Map<String, dynamic>?> getArtwork(
    String trackId, {
    String? path,
    int maxDim = 0,
  }) async {
    artworkRequests.add(trackId);
    final cachePath = artworkById[trackId];
    if (cachePath == null) {
      return const <String, dynamic>{'found': false};
    }
    return <String, dynamic>{'found': true, 'cache_path': cachePath};
  }
}

CanonicalAlbumDetail _makeDetail(String id, {int preference = 0}) {
  return CanonicalAlbumDetail(
    id: id,
    title: 'Album $id',
    artistName: 'Artist',
    releaseYear: 2025,
    primaryVersionId: 'ver-$id',
    preference: preference,
    versions: <AlbumVersionInfo>[
      AlbumVersionInfo(
        id: 'ver-$id',
        provider: 'local',
        externalAlbumId: 'ext-$id',
        codec: 'FLAC',
        sampleRateHz: 96000,
        bitDepth: 24,
        editionLabel: '',
        isPrimary: true,
        tracks: <AlbumVersionTrackInfo>[
          AlbumVersionTrackInfo(
            id: 'trk-$id',
            title: 'Track $id',
            discNumber: 1,
            trackNumber: 1,
            durationMs: 180000,
            codec: 'FLAC',
            sampleRateHz: 96000,
            bitDepth: 24,
            externalTrackId: '/music/$id.flac',
          ),
        ],
      ),
    ],
  );
}

void main() {
  group('LibraryIndexCache bounded LRU eviction', () {
    test(
      'default bounds cap albumDetailsById at 128 and artworkPathCache at 300 while keeping albumsById summaries',
      () {
        final cache = LibraryIndexCache();
        addTearDown(cache.dispose);

        for (var i = 0; i < 140; i++) {
          cache.putAlbumDetailSync(_makeDetail('alb-$i'));
        }
        expect(cache.albumDetailsById.length, equals(128));
        expect(cache.albumsById.length, equals(140));
        expect(cache.albumDetailsById.containsKey('alb-0'), isFalse);
        expect(cache.albumDetailsById.containsKey('alb-11'), isFalse);
        expect(cache.albumDetailsById.containsKey('alb-12'), isTrue);
        expect(cache.albumDetailsById.containsKey('alb-139'), isTrue);

        for (var i = 0; i < 320; i++) {
          cache.setArtworkPathSync('art-$i', '/cache/art-$i.png');
        }
        expect(cache.artworkPathCache.length, equals(300));
        expect(cache.hasArtworkCached('art-0'), isFalse);
        expect(cache.hasArtworkCached('art-19'), isFalse);
        expect(cache.hasArtworkCached('art-20'), isTrue);
        expect(cache.hasArtworkCached('art-319'), isTrue);
      },
    );

    test(
      'albumDetailsById promotes hits on getAlbumDetailSync, loadAlbumDetail, seedSync, and updateEntityPreferenceSync',
      () async {
        final service = _LruCountingAudioService();
        addTearDown(service.dispose);
        for (var i = 0; i < 5; i++) {
          service.detailsById['alb-$i'] = _makeDetail('alb-$i');
        }

        final cache = LibraryIndexCache(maxAlbumDetails: 3);
        addTearDown(cache.dispose);

        cache.seedSync(
          details: [
            _makeDetail('alb-0'),
            _makeDetail('alb-1'),
            _makeDetail('alb-2'),
          ],
        );
        expect(cache.albumDetailsById.length, equals(3));

        // Promote alb-0 via synchronous lookup, so alb-1 becomes the LRU entry.
        expect(cache.getAlbumDetailSync('alb-0')?.id, equals('alb-0'));
        cache.putAlbumDetailSync(_makeDetail('alb-3'));
        expect(cache.albumDetailsById.containsKey('alb-1'), isFalse);
        expect(
          cache.albumDetailsById.keys.toList(),
          equals(['alb-2', 'alb-0', 'alb-3']),
        );

        // Promote alb-2 via loadAlbumDetail (cache hit: 0 service calls).
        final loaded = await cache.loadAlbumDetail(service, 'alb-2');
        expect(loaded?.id, equals('alb-2'));
        expect(service.albumDetailRequests, isEmpty);

        // Promote alb-0 via preference update, leaving alb-3 as LRU.
        cache.updateEntityPreferenceSync('album', 'alb-0', 1);
        expect(cache.albumDetailsById['alb-0']?.preference, equals(1));

        // Loading uncached alb-4 evicts alb-3, keeping alb-2 and alb-0.
        final fetched = await cache.loadAlbumDetail(service, 'alb-4');
        expect(fetched?.id, equals('alb-4'));
        expect(service.albumDetailRequests, equals(['alb-4']));
        expect(cache.albumDetailsById.containsKey('alb-3'), isFalse);
        expect(
          cache.albumDetailsById.keys.toList(),
          equals(['alb-2', 'alb-0', 'alb-4']),
        );
      },
    );

    test(
      'artworkPathCache promotes hits on getArtworkPathSync and resolveArtworkPath and preserves negative-cached null entries',
      () async {
        final service = _LruCountingAudioService();
        addTearDown(service.dispose);
        service.artworkById['art-4'] = '/cache/art-4.png';

        final cache = LibraryIndexCache(maxArtworkPaths: 3);
        addTearDown(cache.dispose);

        cache.setArtworkPathSync('art-0', null);
        cache.setArtworkPathSync('art-1', '/cache/art-1.png');
        cache.setArtworkPathSync('art-2', '/cache/art-2.png');

        // Reading negative-cached null entry must preserve it and promote it to MRU.
        expect(cache.getArtworkPathSync('art-0'), isNull);
        expect(cache.hasArtworkCached('art-0'), isTrue);

        // Insert art-3 -> evicts art-1 (now LRU), keeps art-0 and art-2.
        cache.setArtworkPathSync('art-3', '/cache/art-3.png');
        expect(cache.hasArtworkCached('art-1'), isFalse);
        expect(cache.hasArtworkCached('art-0'), isTrue);
        expect(cache.hasArtworkCached('art-2'), isTrue);
        expect(cache.hasArtworkCached('art-3'), isTrue);

        // Cache hit via resolveArtworkPath promotes art-2 without calling AudioService.
        final hit = await cache.resolveArtworkPath(service, 'art-2');
        expect(hit, equals('/cache/art-2.png'));
        expect(service.artworkRequests, isEmpty);

        // Resolving uncached art-4 evicts art-0 (LRU), keeping art-3, art-2, art-4.
        final resolved = await cache.resolveArtworkPath(service, 'art-4');
        expect(resolved, equals('/cache/art-4.png'));
        expect(service.artworkRequests, equals(['art-4']));
        expect(cache.hasArtworkCached('art-0'), isFalse);
        expect(
          cache.artworkPathCache.keys.map((k) => k.$1).toList(),
          equals(['art-3', 'art-2', 'art-4']),
        );
      },
    );
  });
}
