import 'package:flutter/foundation.dart';

import '../services/streaming/track_matcher.dart';

enum ReleaseKind {
  album('album', '專輯'),
  ep('ep', 'EP'),
  single('single', '單曲');

  final String id;
  final String label;
  const ReleaseKind(this.id, this.label);

  static ReleaseKind fromRaw(String? raw, {int? trackCount}) {
    final lower = raw?.trim().toLowerCase() ?? '';
    if (lower == 'ep' || lower.contains('ep')) return ReleaseKind.ep;
    if (lower == 'single' || lower.contains('single')) {
      return ReleaseKind.single;
    }
    if (lower == 'album' || lower == 'lp') return ReleaseKind.album;
    if (trackCount != null && trackCount > 0) {
      if (trackCount <= 2) return ReleaseKind.single;
      if (trackCount <= 6) return ReleaseKind.ep;
    }
    return ReleaseKind.album;
  }
}

enum ReleaseTimeBucket {
  thisWeek('本週發行'),
  recent('近期發行');

  final String label;
  const ReleaseTimeBucket(this.label);
}

@immutable
class ReleaseRadarItem {
  final String id;
  final String title;
  final String artist;
  final String? artistId;
  final ReleaseKind kind;
  final DateTime releaseDate;
  final bool isExactDate;
  final String? coverUrl;
  final String providerKind;
  final String? localAlbumId;
  final String? streamingAlbumId;
  final int? trackCount;
  final bool isFollowedArtist;

  const ReleaseRadarItem({
    required this.id,
    required this.title,
    required this.artist,
    this.artistId,
    required this.kind,
    required this.releaseDate,
    this.isExactDate = true,
    this.coverUrl,
    this.providerKind = 'local',
    this.localAlbumId,
    this.streamingAlbumId,
    this.trackCount,
    this.isFollowedArtist = true,
  });

  String get formattedDate {
    final y = releaseDate.year.toString().padLeft(4, '0');
    if (!isExactDate) return y;
    final m = releaseDate.month.toString().padLeft(2, '0');
    final d = releaseDate.day.toString().padLeft(2, '0');
    return '$y-$m-$d';
  }

  String get providerLabel => switch (providerKind.trim().toLowerCase()) {
    'deezer' => 'Deezer',
    'qobuz' => 'Qobuz',
    'tidal' => 'Tidal',
    'apple_music' || 'apple' => 'Apple Music',
    'youtube_music' || 'ytm' => 'YouTube Music',
    'local' || '' => '本機曲庫',
    _ => providerKind,
  };

  Map<String, dynamic> toJson() => <String, dynamic>{
    'id': id,
    'title': title,
    'artist': artist,
    'artist_id': ?artistId,
    'kind': kind.id,
    'release_date': releaseDate.toUtc().toIso8601String(),
    'is_exact_date': isExactDate,
    'cover_url': ?coverUrl,
    'provider_kind': providerKind,
    'local_album_id': ?localAlbumId,
    'streaming_album_id': ?streamingAlbumId,
    if (trackCount != null) 'track_count': trackCount,
    'is_followed_artist': isFollowedArtist,
  };

  factory ReleaseRadarItem.fromJson(Map<String, dynamic> json) {
    final rawDate = json['release_date']?.toString();
    final parsed = ReleaseRadarAggregator.parseReleaseDate(rawDate);
    final count = (json['track_count'] as num?)?.toInt();
    return ReleaseRadarItem(
      id: json['id']?.toString() ?? '',
      title: json['title']?.toString() ?? '未命名發行',
      artist: json['artist']?.toString() ?? '未知藝術家',
      artistId: json['artist_id']?.toString(),
      kind: ReleaseKind.fromRaw(json['kind']?.toString(), trackCount: count),
      releaseDate: parsed?.date ?? DateTime.utc(1970, 1, 1),
      isExactDate: json['is_exact_date'] == true && (parsed?.isExact ?? false),
      coverUrl: json['cover_url']?.toString(),
      providerKind: json['provider_kind']?.toString() ?? 'local',
      localAlbumId: json['local_album_id']?.toString(),
      streamingAlbumId: json['streaming_album_id']?.toString(),
      trackCount: count,
      isFollowedArtist: json['is_followed_artist'] != false,
    );
  }
}

class ReleaseRadarAggregator {
  ReleaseRadarAggregator._();

  static final RegExp _ymdRegex = RegExp(r'^(\d{4})-(\d{1,2})-(\d{1,2})');
  static final RegExp _ymRegex = RegExp(r'^(\d{4})-(\d{1,2})$');
  static final RegExp _yRegex = RegExp(r'^(\d{4})$');

  static ({DateTime date, bool isExact})? parseReleaseDate(
    String? raw, {
    int? fallbackYear,
  }) {
    final trimmed = raw?.trim() ?? '';
    if (trimmed.isNotEmpty) {
      final ymd = _ymdRegex.firstMatch(trimmed);
      if (ymd != null) {
        final y = int.tryParse(ymd.group(1)!);
        final m = int.tryParse(ymd.group(2)!);
        final d = int.tryParse(ymd.group(3)!);
        if (y != null &&
            m != null &&
            d != null &&
            y >= 1900 &&
            m >= 1 &&
            m <= 12 &&
            d >= 1 &&
            d <= 31) {
          return (date: DateTime.utc(y, m, d), isExact: true);
        }
      }
      final ym = _ymRegex.firstMatch(trimmed);
      if (ym != null) {
        final y = int.tryParse(ym.group(1)!);
        final m = int.tryParse(ym.group(2)!);
        if (y != null && m != null && y >= 1900 && m >= 1 && m <= 12) {
          return (date: DateTime.utc(y, m, 1), isExact: false);
        }
      }
      final yMatch = _yRegex.firstMatch(trimmed);
      if (yMatch != null) {
        final y = int.tryParse(yMatch.group(1)!);
        if (y != null && y >= 1900 && y <= 2100) {
          return (date: DateTime.utc(y, 1, 1), isExact: false);
        }
      }
      final iso = DateTime.tryParse(trimmed)?.toUtc();
      if (iso != null) {
        return (date: DateTime.utc(iso.year, iso.month, iso.day), isExact: true);
      }
    }
    if (fallbackYear != null && fallbackYear >= 1900 && fallbackYear <= 2100) {
      return (date: DateTime.utc(fallbackYear, 1, 1), isExact: false);
    }
    return null;
  }

  static int _qualityScore(ReleaseRadarItem item) {
    var score = 0;
    if (item.isExactDate) score += 8;
    if (item.coverUrl != null && item.coverUrl!.trim().isNotEmpty) score += 4;
    if (item.isFollowedArtist) score += 2;
    if (item.localAlbumId != null && item.localAlbumId!.isNotEmpty) score += 1;
    return score;
  }

  /// Deduplicates releases by normalized `(artist, title)` and sorts descending
  /// by `releaseDate` with deterministic tie-breakers.
  static List<ReleaseRadarItem> sortAndDeduplicate(
    Iterable<ReleaseRadarItem> items,
  ) {
    final deduped = <String, ReleaseRadarItem>{};
    for (final item in items) {
      final normArtist = TrackMatcher.normalizeArtistForMatching(item.artist);
      final normTitle = TrackMatcher.normalizeTitleForMatching(item.title);
      final key = (normArtist.isEmpty && normTitle.isEmpty)
          ? item.id
          : '$normArtist::$normTitle';
      final existing = deduped[key];
      if (existing == null || _qualityScore(item) > _qualityScore(existing)) {
        deduped[key] = item;
      }
    }

    final sorted = deduped.values.toList(growable: false)
      ..sort((a, b) {
        final byDate = b.releaseDate.compareTo(a.releaseDate);
        if (byDate != 0) return byDate;
        if (a.isExactDate != b.isExactDate) {
          return a.isExactDate ? -1 : 1;
        }
        if (a.isFollowedArtist != b.isFollowedArtist) {
          return a.isFollowedArtist ? -1 : 1;
        }
        final byArtist = a.artist.toLowerCase().compareTo(
          b.artist.toLowerCase(),
        );
        if (byArtist != 0) return byArtist;
        return a.title.toLowerCase().compareTo(b.title.toLowerCase());
      });
    return List<ReleaseRadarItem>.unmodifiable(sorted);
  }

  static ({List<ReleaseRadarItem> thisWeek, List<ReleaseRadarItem> recent})
  partitionByRecency(
    List<ReleaseRadarItem> sorted, {
    required DateTime now,
    int thisWeekDays = 7,
    int maxRecentDays = 90,
  }) {
    final today = DateTime.utc(now.year, now.month, now.day);
    final weekCutoff = today.subtract(Duration(days: thisWeekDays));
    final recentCutoff = today.subtract(Duration(days: maxRecentDays));

    final thisWeek = <ReleaseRadarItem>[];
    final recent = <ReleaseRadarItem>[];

    for (final item in sorted) {
      final d = DateTime.utc(
        item.releaseDate.year,
        item.releaseDate.month,
        item.releaseDate.day,
      );
      if (!d.isBefore(weekCutoff)) {
        thisWeek.add(item);
      } else if (!d.isBefore(recentCutoff)) {
        recent.add(item);
      }
    }

    return (
      thisWeek: List<ReleaseRadarItem>.unmodifiable(thisWeek),
      recent: List<ReleaseRadarItem>.unmodifiable(recent),
    );
  }
}
