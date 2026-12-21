import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data' show BytesBuilder;

import 'package:flutter/foundation.dart';

import '../models/ai_music_filter_models.dart';
import '../models/playback_state.dart';
import '../models/recommendation_models.dart';
import '../models/streaming_models.dart';
import 'recommendation_settings_controller.dart';
import 'streaming/streaming_provider.dart';

typedef BoundedTextFetcher = Future<String> Function(Uri uri);

class AiFilterFetchException implements Exception {
  final String message;

  const AiFilterFetchException(this.message);

  @override
  String toString() => 'AiFilterFetchException: $message';
}

/// Fetches community AI blocklists asynchronously with strict response size cap
/// (`<= 8 MB`), timeout enforcement, local disk cache, and fast matching.
class AiMusicFilterService extends ChangeNotifier {
  static const String defaultSoulOverAiUrl =
      'https://raw.githubusercontent.com/xoundbyte/soul-over-ai/main/dist/artists.json';
  static const String defaultAiSListUrl =
      'https://raw.githubusercontent.com/Override92/AiSList/main/list.txt';
  static const int defaultMaxResponseBytes = 8 * 1024 * 1024;
  static const Duration defaultRequestTimeout = Duration(seconds: 12);
  static const Duration defaultCacheTtl = Duration(hours: 24);

  final RecommendationSettingsController settings;
  final Uri soulOverAiUri;
  final Uri aiSListUri;
  final File? cacheFileOverride;
  final int maxResponseBytes;
  final Duration requestTimeout;
  final Duration cacheTtl;
  final DateTime Function() _clock;
  final BoundedTextFetcher? fetcherOverride;
  final HttpClient Function()? httpClientFactory;
  final bool autoRefreshNetwork;

  AiBlocklistSnapshot _snapshot = AiBlocklistSnapshot.empty();
  bool _isRefreshing = false;
  String? _lastError;
  Future<bool>? _inFlightRefresh;
  bool _disposed = false;
  late bool _lastFilterEnabled;
  late bool _lastShowBadge;

  AiMusicFilterService({
    required this.settings,
    Uri? soulOverAiUri,
    Uri? aiSListUri,
    this.cacheFileOverride,
    this.maxResponseBytes = defaultMaxResponseBytes,
    this.requestTimeout = defaultRequestTimeout,
    this.cacheTtl = defaultCacheTtl,
    DateTime Function()? clock,
    this.fetcherOverride,
    this.httpClientFactory,
    bool? autoRefreshNetwork,
  }) : soulOverAiUri = soulOverAiUri ?? Uri.parse(defaultSoulOverAiUrl),
       aiSListUri = aiSListUri ?? Uri.parse(defaultAiSListUrl),
       _clock = clock ?? (() => DateTime.now().toUtc()),
       autoRefreshNetwork =
           autoRefreshNetwork ?? !Platform.environment.containsKey('FLUTTER_TEST'),
       _lastFilterEnabled = settings.filterAiMusicEnabled,
       _lastShowBadge = settings.showAiMusicBadge {
    settings.addListener(_onSettingsChanged);
  }

  AiBlocklistSnapshot get snapshot => _snapshot;
  bool get isRefreshing => _isRefreshing;
  String? get lastError => _lastError;
  int get entryCount => _snapshot.totalKeys;
  bool get filterEnabled => settings.filterAiMusicEnabled;
  bool get showBadgeEnabled => settings.showAiMusicBadge;

  void _onSettingsChanged() {
    if (_disposed) return;
    final nextFilter = settings.filterAiMusicEnabled;
    final nextBadge = settings.showAiMusicBadge;
    if (nextFilter == _lastFilterEnabled && nextBadge == _lastShowBadge) return;
    _lastFilterEnabled = nextFilter;
    _lastShowBadge = nextBadge;
    notifyListeners();
    if (nextFilter && _isCacheMissingOrStale()) {
      unawaited(initialize());
    }
  }

  File? _resolveCacheFile() {
    if (cacheFileOverride != null) return cacheFileOverride;
    if (Platform.environment.containsKey('FLUTTER_TEST')) return null;
    final localAppData = Platform.environment['LOCALAPPDATA'];
    if (localAppData != null && localAppData.trim().isNotEmpty) {
      final sep = Platform.pathSeparator;
      return File(
        '${localAppData.trim()}${sep}LuminaAudio${sep}ai_blocklist_cache.json',
      );
    }
    return File(
      '${Directory.systemTemp.path}${Platform.pathSeparator}lumina_ai_blocklist_cache.json',
    );
  }

  bool _isCacheMissingOrStale() {
    if (_snapshot.isEmpty || _snapshot.fetchedAt == null) return true;
    final age = _clock().difference(_snapshot.fetchedAt!);
    return age.isNegative || age >= cacheTtl;
  }

  /// Loads cached blocklists from disk and triggers background network refresh
  /// if stale and permitted by runtime environment.
  Future<void> initialize() async {
    if (_disposed) return;
    await _loadCache();
    if (_disposed) return;
    if (_isCacheMissingOrStale() &&
        (autoRefreshNetwork || fetcherOverride != null)) {
      await refreshNow();
    }
  }

  Future<void> _loadCache() async {
    final file = _resolveCacheFile();
    if (file == null) return;
    try {
      if (!await file.exists() || _disposed) return;
      final raw = await file.readAsString();
      if (_disposed || raw.trim().isEmpty) return;
      final decoded = jsonDecode(raw);
      if (decoded is Map) {
        final loaded = AiBlocklistSnapshot.fromJson(
          Map<String, dynamic>.from(decoded),
        );
        if (!loaded.isEmpty) {
          _snapshot = loaded;
          notifyListeners();
        }
      }
    } catch (_) {
      // Corrupted cache degrades gracefully to fresh network fetch.
    }
  }

  Future<void> _persistCache(AiBlocklistSnapshot snap) async {
    final file = _resolveCacheFile();
    if (file == null) return;
    try {
      if (!await file.parent.exists()) {
        await file.parent.create(recursive: true);
      }
      final encoded = jsonEncode(snap.toJson());
      final tmp = File('${file.path}.tmp');
      await tmp.writeAsString(encoded, flush: true);
      try {
        await tmp.rename(file.path);
      } catch (_) {
        if (await file.exists()) await file.delete();
        await tmp.rename(file.path);
      }
    } catch (_) {}
  }

  /// Fetches remote text enforcing strict [maxBytes] byte limit and [timeout].
  static Future<String> fetchTextBounded(
    Uri uri, {
    int maxBytes = defaultMaxResponseBytes,
    Duration timeout = defaultRequestTimeout,
    HttpClient Function()? httpClientFactory,
  }) async {
    if (maxBytes <= 0) {
      throw const AiFilterFetchException('Invalid maxBytes limit');
    }
    final client =
        httpClientFactory?.call() ??
        createIpv4HttpClient(connectionTimeout: timeout);
    final deadline = DateTime.now().add(timeout);

    Duration remaining() {
      final rem = deadline.difference(DateTime.now());
      return rem.isNegative ? Duration.zero : rem;
    }

    try {
      final req = await client
          .getUrl(uri)
          .timeout(remaining(), onTimeout: () {
            throw TimeoutException('Request open timeout', timeout);
          });
      req.headers.set('User-Agent', 'LuminaAudio/0.2.7');
      req.headers.set('Accept', 'application/json, text/plain');

      final resp = await req.close().timeout(
        remaining(),
        onTimeout: () => throw TimeoutException('Response timeout', timeout),
      );
      if (resp.statusCode < 200 || resp.statusCode >= 300) {
        throw AiFilterFetchException('HTTP ${resp.statusCode} for ${uri.host}');
      }
      if (resp.contentLength > maxBytes) {
        throw AiFilterFetchException(
          'Response size ${resp.contentLength} bytes exceeds $maxBytes byte limit',
        );
      }

      final builder = BytesBuilder(copy: false);
      var total = 0;
      await for (final chunk in resp.timeout(
        remaining(),
        onTimeout: (_) => throw TimeoutException('Stream read timeout', timeout),
      )) {
        total += chunk.length;
        if (total > maxBytes) {
          throw AiFilterFetchException(
            'Streaming response exceeded $maxBytes byte limit',
          );
        }
        builder.add(chunk);
      }
      return utf8.decode(builder.takeBytes(), allowMalformed: true);
    } on TimeoutException {
      throw AiFilterFetchException('Timed out after ${timeout.inSeconds}s');
    } on AiFilterFetchException {
      rethrow;
    } catch (e) {
      throw AiFilterFetchException(e.toString());
    } finally {
      try {
        client.close(force: true);
      } catch (_) {}
    }
  }

  Future<String> _fetchSource(Uri uri) {
    final override = fetcherOverride;
    if (override != null) return override(uri);
    return fetchTextBounded(
      uri,
      maxBytes: maxResponseBytes,
      timeout: requestTimeout,
      httpClientFactory: httpClientFactory,
    );
  }

  /// Refreshes both Soul Over AI and AiSList concurrently (single-flight).
  Future<bool> refreshNow({bool force = true}) {
    if (_disposed) return Future<bool>.value(false);
    final existing = _inFlightRefresh;
    if (existing != null) return existing;
    if (!force && !_isCacheMissingOrStale()) {
      return Future<bool>.value(true);
    }

    final future = _performRefresh().whenComplete(() {
      _inFlightRefresh = null;
    });
    _inFlightRefresh = future;
    return future;
  }

  Future<bool> _performRefresh() async {
    _isRefreshing = true;
    _lastError = null;
    notifyListeners();

    final now = _clock();
    final errors = <String>[];
    AiBlocklistSnapshot? soulSnap;
    AiBlocklistSnapshot? aisSnap;

    await Future.wait<void>([
      () async {
        try {
          final raw = await _fetchSource(soulOverAiUri);
          soulSnap = AiBlocklistSnapshot.parseSoulOverAiJson(
            raw,
            fetchedAt: now,
          );
        } catch (e) {
          errors.add('Soul Over AI: $e');
        }
      }(),
      () async {
        try {
          final raw = await _fetchSource(aiSListUri);
          aisSnap = AiBlocklistSnapshot.parseAiSListPayload(
            raw,
            fetchedAt: now,
          );
        } catch (e) {
          errors.add('AiSList: $e');
        }
      }(),
    ]);

    if (_disposed) return false;
    _isRefreshing = false;

    final combined = <AiBlocklistSnapshot>[
      ?soulSnap,
      ?aisSnap,
    ].fold<AiBlocklistSnapshot?>(null, (acc, next) {
      return acc == null ? next : acc.merge(next);
    });

    if (combined != null && (!combined.isEmpty || _snapshot.isEmpty)) {
      _snapshot = combined;
      _lastError = errors.isEmpty ? null : errors.join('；');
      await _persistCache(combined);
      if (!_disposed) notifyListeners();
      return errors.isEmpty;
    }

    _lastError = errors.isEmpty ? '未能解析任何清單項目' : errors.join('；');
    notifyListeners();
    return false;
  }

  void seedSnapshot(AiBlocklistSnapshot snapshot) {
    if (_disposed) return;
    _snapshot = snapshot;
    notifyListeners();
  }

  AiMusicMatch? matchArtist(String artist, {String? artistId}) =>
      _snapshot.matchArtist(artist, artistId: artistId);

  AiMusicMatch? matchTrack(TrackInfo track) => _snapshot.matchTrack(track);

  AiMusicMatch? matchMetadata(TrackMetadata meta) =>
      _snapshot.matchMetadata(meta);

  bool shouldFilterTrack(TrackInfo track) =>
      settings.filterAiMusicEnabled && matchTrack(track) != null;

  bool shouldFilterMetadata(TrackMetadata meta) =>
      settings.filterAiMusicEnabled && matchMetadata(meta) != null;

  bool shouldFilterArtist(String artist, {String? artistId}) =>
      settings.filterAiMusicEnabled &&
      matchArtist(artist, artistId: artistId) != null;

  AiMusicMatch? badgeMatchForTrack(TrackInfo track) {
    if (!settings.showAiMusicBadge) return null;
    return matchTrack(track);
  }

  List<TrackInfo> filterTracks(Iterable<TrackInfo> tracks) {
    if (!settings.filterAiMusicEnabled || _snapshot.isEmpty) {
      return List<TrackInfo>.unmodifiable(tracks);
    }
    return tracks
        .where((t) => matchTrack(t) == null)
        .toList(growable: false);
  }

  List<StreamingAlbum> filterStreamingAlbums(Iterable<StreamingAlbum> albums) {
    if (!settings.filterAiMusicEnabled || _snapshot.isEmpty) {
      return List<StreamingAlbum>.unmodifiable(albums);
    }
    return albums
        .where((a) => matchArtist(a.artist) == null)
        .toList(growable: false);
  }

  @override
  void dispose() {
    _disposed = true;
    settings.removeListener(_onSettingsChanged);
    super.dispose();
  }
}
