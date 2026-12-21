import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../models/release_radar_models.dart';
import '../models/streaming_models.dart';
import '../models/studio_models.dart';
import 'ai_music_filter_service.dart';
import 'audio_service.dart';
import 'library_index_cache.dart';
import 'streaming/streaming_manager.dart';
import 'streaming/streaming_provider.dart';

typedef RemoteArtistReleasesFetcher =
    Future<List<ReleaseRadarItem>> Function(
      String artistName, {
      CancellationToken? cancel,
    });

/// Aggregates recent albums, EPs, and singles from library/favorite/followed
/// artists sorted newest-first into `thisWeek` and `recent` Release Radar buckets.
class ReleaseRadarService extends ChangeNotifier {
  static const Duration defaultCacheTtl = Duration(hours: 6);
  static const int maxRemoteArtistsPerRefresh = 12;

  final AudioService audioService;
  final LibraryIndexCache? libraryCache;
  final StreamingManager? streamingManager;
  final AiMusicFilterService? aiMusicFilter;
  final File? cacheFileOverride;
  final DateTime Function() _clock;
  final RemoteArtistReleasesFetcher? remoteArtistFetcher;
  final StreamingHttpClient _http;
  final bool autoFetchRemote;

  final Set<String> _followedArtists = <String>{};
  List<ReleaseRadarItem> _remoteReleases = const <ReleaseRadarItem>[];
  List<ReleaseRadarItem> _allReleases = const <ReleaseRadarItem>[];
  List<ReleaseRadarItem> _thisWeekReleases = const <ReleaseRadarItem>[];
  List<ReleaseRadarItem> _recentReleases = const <ReleaseRadarItem>[];

  bool _isLoading = false;
  DateTime? _lastRefreshedAt;
  String? _lastError;
  Future<void>? _inFlightRefresh;
  CancellationToken? _activeCancel;
  bool _disposed = false;

  ReleaseRadarService({
    required this.audioService,
    this.libraryCache,
    this.streamingManager,
    this.aiMusicFilter,
    this.cacheFileOverride,
    DateTime Function()? clock,
    this.remoteArtistFetcher,
    HttpClient Function()? httpClientFactory,
    bool? autoFetchRemote,
  }) : _clock = clock ?? DateTime.now,
       _http = StreamingHttpClient(
         clientFactory: httpClientFactory,
         timeout: const Duration(seconds: 10),
       ),
       autoFetchRemote =
           autoFetchRemote ?? !Platform.environment.containsKey('FLUTTER_TEST') {
    libraryCache?.addListener(_onSourceChanged);
    streamingManager?.addListener(_onSourceChanged);
    aiMusicFilter?.addListener(_onSourceChanged);
    rebuildFromLocalSources(notify: false);
  }

  List<ReleaseRadarItem> get allReleases => _allReleases;
  List<ReleaseRadarItem> get thisWeekReleases => _thisWeekReleases;
  List<ReleaseRadarItem> get recentReleases => _recentReleases;
  bool get hasReleases => _allReleases.isNotEmpty;
  bool get isLoading => _isLoading;
  DateTime? get lastRefreshedAt => _lastRefreshedAt;
  String? get lastError => _lastError;

  Set<String> get trackedArtistNames => Set<String>.unmodifiable(_collectTrackedArtists().ordered);

  bool isArtistFollowed(String artist) =>
      _followedArtists.contains(artist.trim().toLowerCase());

  void followArtist(String artist) {
    final norm = artist.trim().toLowerCase();
    if (norm.isEmpty || !_followedArtists.add(norm)) return;
    rebuildFromLocalSources();
  }

  void unfollowArtist(String artist) {
    final norm = artist.trim().toLowerCase();
    if (!_followedArtists.remove(norm)) return;
    rebuildFromLocalSources();
  }

  void _onSourceChanged() {
    if (_disposed) return;
    rebuildFromLocalSources();
  }

  File? _resolveCacheFile() {
    if (cacheFileOverride != null) return cacheFileOverride;
    if (Platform.environment.containsKey('FLUTTER_TEST')) return null;
    final localAppData = Platform.environment['LOCALAPPDATA'];
    if (localAppData != null && localAppData.trim().isNotEmpty) {
      final sep = Platform.pathSeparator;
      return File(
        '${localAppData.trim()}${sep}LuminaAudio${sep}release_radar_cache.json',
      );
    }
    return File(
      '${Directory.systemTemp.path}${Platform.pathSeparator}lumina_release_radar_cache.json',
    );
  }

  ({List<String> ordered, Set<String> preferredLower, Set<String> bannedLower})
  _collectTrackedArtists() {
    final banned = <String>{};
    final preferredDisplay = <String, String>{};
    final libraryDisplay = <String, String>{};

    void recordPreferred(String raw) {
      final t = raw.trim();
      final k = t.toLowerCase();
      if (t.isEmpty || k == 'unknown artist' || k == '未知藝術家') return;
      preferredDisplay.putIfAbsent(k, () => t);
    }

    void recordLibrary(String raw) {
      final t = raw.trim();
      final k = t.toLowerCase();
      if (t.isEmpty || k == 'unknown artist' || k == '未知藝術家') return;
      libraryDisplay.putIfAbsent(k, () => t);
    }

    for (final followed in _followedArtists) {
      preferredDisplay.putIfAbsent(followed, () => followed);
    }

    if (libraryCache != null) {
      for (final art in libraryCache!.artists) {
        if (art.preference == -1) {
          banned.add(art.displayName.trim().toLowerCase());
        } else if (art.preference > 0) {
          recordPreferred(art.displayName);
        } else {
          recordLibrary(art.displayName);
        }
      }
      for (final alb in libraryCache!.albums) {
        if (alb.preference == -1) continue;
        if (alb.preference > 0) {
          recordPreferred(alb.artist);
        } else {
          recordLibrary(alb.artist);
        }
      }
    }

    for (final t in audioService.queue) {
      if (t.preference == -1) continue;
      final name = t.effectiveAlbumArtist.isNotEmpty
          ? t.effectiveAlbumArtist
          : t.artist;
      if (t.preference > 0) {
        recordPreferred(name);
      } else {
        recordLibrary(name);
      }
    }

    final ordered = <String>[];
    final seen = <String>{};
    for (final map in [preferredDisplay, libraryDisplay]) {
      for (final entry in map.entries) {
        if (!banned.contains(entry.key) && seen.add(entry.key)) {
          ordered.add(entry.value);
        }
      }
    }
    return (
      ordered: ordered,
      preferredLower: preferredDisplay.keys.toSet(),
      bannedLower: banned,
    );
  }

  /// Recomputes release buckets immediately from local library + cached remote releases.
  void rebuildFromLocalSources({bool notify = true}) {
    if (_disposed) return;
    final now = _clock();
    final tracked = _collectTrackedArtists();
    final minYear = now.year - 1;
    final items = <ReleaseRadarItem>[..._remoteReleases];

    if (libraryCache != null) {
      for (final CanonicalAlbumSummary alb in libraryCache!.albums) {
        if (alb.preference == -1 || alb.isHidden) continue;
        final year = alb.year;
        if (year == null || year < minYear) continue;
        final parsed = ReleaseRadarAggregator.parseReleaseDate(
          null,
          fallbackYear: year,
        );
        if (parsed == null) continue;
        final isFollowed =
            alb.preference > 0 ||
            tracked.preferredLower.contains(alb.artist.trim().toLowerCase());
        items.add(
          ReleaseRadarItem(
            id: 'local:${alb.id}',
            title: alb.title,
            artist: alb.artist,
            kind: ReleaseKind.fromRaw(
              alb.editionLabel,
              trackCount: alb.trackCount,
            ),
            releaseDate: parsed.date,
            isExactDate: false,
            coverUrl: alb.coverUrl,
            providerKind: alb.provider ?? 'local',
            localAlbumId: alb.id,
            trackCount: alb.trackCount,
            isFollowedArtist: isFollowed,
          ),
        );
      }
    }

    if (streamingManager != null) {
      for (final StreamingAlbum alb in streamingManager!.allRecommendedAlbums()) {
        final year = alb.year;
        if (year != null && year < minYear) continue;
        final parsed = ReleaseRadarAggregator.parseReleaseDate(
          null,
          fallbackYear: year ?? now.year,
        );
        if (parsed == null) continue;
        items.add(
          ReleaseRadarItem(
            id: 'streaming:${alb.providerKind}:${alb.id}',
            title: alb.title,
            artist: alb.artist,
            kind: ReleaseKind.fromRaw(null, trackCount: alb.trackCount),
            releaseDate: parsed.date,
            isExactDate: false,
            coverUrl: alb.coverUrl,
            providerKind: alb.providerKind,
            streamingAlbumId: alb.id,
            trackCount: alb.trackCount,
            isFollowedArtist: tracked.preferredLower.contains(
              alb.artist.trim().toLowerCase(),
            ),
          ),
        );
      }
    }

    final filtered = items.where((item) {
      final artistLower = item.artist.trim().toLowerCase();
      if (tracked.bannedLower.contains(artistLower)) return false;
      if (aiMusicFilter?.shouldFilterArtist(
            item.artist,
            artistId: item.artistId,
          ) ==
          true) {
        return false;
      }
      return true;
    });

    final sorted = ReleaseRadarAggregator.sortAndDeduplicate(filtered);
    final buckets = ReleaseRadarAggregator.partitionByRecency(sorted, now: now);

    _allReleases = sorted;
    _thisWeekReleases = buckets.thisWeek;
    _recentReleases = buckets.recent;

    if (notify) {
      notifyListeners();
    }
  }

  /// Loads cached releases and optionally queries public release dates for top tracked artists.
  Future<void> refresh({bool forceRemote = false}) {
    if (_disposed) return Future<void>.value();
    final existing = _inFlightRefresh;
    if (existing != null && !forceRemote) return existing;

    _activeCancel?.cancel();
    final cancel = CancellationToken();
    _activeCancel = cancel;

    final future = _performRefresh(
      forceRemote: forceRemote,
      cancel: cancel,
    ).whenComplete(() {
      if (identical(_activeCancel, cancel)) _activeCancel = null;
      _inFlightRefresh = null;
    });
    _inFlightRefresh = future;
    return future;
  }

  Future<void> _performRefresh({
    required bool forceRemote,
    required CancellationToken cancel,
  }) async {
    _isLoading = true;
    _lastError = null;
    notifyListeners();

    try {
      await _loadCacheIfNeeded();
      if (_disposed || cancel.isCancelled) return;

      final stale =
          _lastRefreshedAt == null ||
          _clock().difference(_lastRefreshedAt!) >= defaultCacheTtl;
      final canFetchRemote = autoFetchRemote || remoteArtistFetcher != null;

      if (canFetchRemote && (forceRemote || stale)) {
        final tracked = _collectTrackedArtists().ordered;
        final targets = tracked.take(maxRemoteArtistsPerRefresh).toList();
        if (targets.isNotEmpty) {
          final fetched = <ReleaseRadarItem>[];
          for (final artistName in targets) {
            if (_disposed || cancel.isCancelled) break;
            try {
              final fetcher = remoteArtistFetcher;
              final items = fetcher != null
                  ? await fetcher(artistName, cancel: cancel)
                  : await _fetchDeezerArtistReleases(artistName, cancel: cancel);
              fetched.addAll(items);
            } catch (_) {}
          }
          if (!_disposed && !cancel.isCancelled && fetched.isNotEmpty) {
            _remoteReleases = ReleaseRadarAggregator.sortAndDeduplicate(
              fetched,
            );
            _lastRefreshedAt = _clock();
            await _persistCache();
          }
        }
      }
      if (!_disposed) {
        rebuildFromLocalSources(notify: false);
      }
    } catch (e) {
      if (!_disposed) _lastError = e.toString();
    } finally {
      if (!_disposed) {
        _isLoading = false;
        notifyListeners();
      }
    }
  }

  Future<void> _loadCacheIfNeeded() async {
    if (_remoteReleases.isNotEmpty) return;
    final file = _resolveCacheFile();
    if (file == null) return;
    try {
      if (!await file.exists() || _disposed) return;
      final raw = await file.readAsString();
      if (_disposed || raw.trim().isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is! Map) return;
      final rawTs = decoded['refreshed_at']?.toString();
      _lastRefreshedAt = rawTs != null ? DateTime.tryParse(rawTs) : null;
      final list = decoded['items'];
      if (list is List) {
        _remoteReleases = list
            .whereType<Map>()
            .map((e) => ReleaseRadarItem.fromJson(Map<String, dynamic>.from(e)))
            .where((r) => r.id.isNotEmpty)
            .toList(growable: false);
      }
    } catch (_) {}
  }

  Future<void> _persistCache() async {
    final file = _resolveCacheFile();
    if (file == null) return;
    try {
      if (!await file.parent.exists()) {
        await file.parent.create(recursive: true);
      }
      final payload = jsonEncode(<String, dynamic>{
        'version': 1,
        'refreshed_at': _clock().toUtc().toIso8601String(),
        'items': _remoteReleases.map((e) => e.toJson()).toList(growable: false),
      });
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(payload, flush: true);
      try {
        await tmp.rename(file.path);
      } catch (_) {
        if (await file.exists()) await file.delete();
        await tmp.rename(file.path);
      }
    } catch (_) {}
  }

  Future<List<ReleaseRadarItem>> _fetchDeezerArtistReleases(
    String artistName, {
    CancellationToken? cancel,
  }) async {
    final searchJson = await _http.requestJson(
      method: 'GET',
      uri: Uri.https('api.deezer.com', '/search/artist', {
        'q': artistName,
        'limit': '3',
      }),
      cancel: cancel,
    );
    final artists = searchJson['data'];
    if (artists is! List || artists.isEmpty || artists.first is! Map) {
      return const <ReleaseRadarItem>[];
    }
    final artistObj = Map<String, dynamic>.from(artists.first as Map);
    final artistId = artistObj['id']?.toString().trim() ?? '';
    final resolvedArtist =
        artistObj['name']?.toString().trim().isNotEmpty == true
        ? artistObj['name'].toString().trim()
        : artistName;
    if (artistId.isEmpty) return const <ReleaseRadarItem>[];

    final albumsJson = await _http.requestJson(
      method: 'GET',
      uri: Uri.https('api.deezer.com', '/artist/$artistId/albums', const {
        'limit': '15',
      }),
      cancel: cancel,
    );
    final rawAlbums = albumsJson['data'];
    if (rawAlbums is! List) return const <ReleaseRadarItem>[];

    final items = <ReleaseRadarItem>[];
    for (final entry in rawAlbums.whereType<Map>()) {
      final map = Map<String, dynamic>.from(entry);
      final id = map['id']?.toString().trim() ?? '';
      final title = map['title']?.toString().trim() ?? '';
      if (id.isEmpty || title.isEmpty) continue;
      final parsed = ReleaseRadarAggregator.parseReleaseDate(
        map['release_date']?.toString(),
      );
      if (parsed == null) continue;
      final count = (map['nb_tracks'] as num?)?.toInt();
      final cover =
          upgradeStreamingCoverUrl(map['cover_xl']?.toString()) ??
          upgradeStreamingCoverUrl(map['cover_big']?.toString()) ??
          upgradeStreamingCoverUrl(map['cover_medium']?.toString());
      items.add(
        ReleaseRadarItem(
          id: 'deezer:$id',
          title: title,
          artist: resolvedArtist,
          artistId: artistId,
          kind: ReleaseKind.fromRaw(
            map['record_type']?.toString(),
            trackCount: count,
          ),
          releaseDate: parsed.date,
          isExactDate: parsed.isExact,
          coverUrl: cover,
          providerKind: 'deezer',
          streamingAlbumId: id,
          trackCount: count,
          isFollowedArtist: true,
        ),
      );
    }
    return items;
  }

  @visibleForTesting
  void seedReleasesForTest(List<ReleaseRadarItem> releases) {
    if (_disposed) return;
    _remoteReleases = List<ReleaseRadarItem>.unmodifiable(releases);
    _lastRefreshedAt = _clock();
    rebuildFromLocalSources();
  }

  @override
  void dispose() {
    _disposed = true;
    _activeCancel?.cancel();
    libraryCache?.removeListener(_onSourceChanged);
    streamingManager?.removeListener(_onSourceChanged);
    aiMusicFilter?.removeListener(_onSourceChanged);
    super.dispose();
  }
}
