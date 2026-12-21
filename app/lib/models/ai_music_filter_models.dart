import 'dart:convert';

import 'package:flutter/foundation.dart';

import 'ai_blocklist_normalizer.dart';
import 'playback_state.dart';
import 'recommendation_models.dart';

export 'ai_blocklist_normalizer.dart';

enum AiMatchReason {
  soulOverAiArtist('Soul Over AI 社群清單'),
  aiSListChannelId('AiSList YouTube 頻道清單'),
  aiSListHandle('AiSList Handle 黑名單');

  final String sourceLabel;
  const AiMatchReason(this.sourceLabel);
}

@immutable
class AiMusicMatch {
  final AiMatchReason reason;
  final String matchedKey;

  const AiMusicMatch({required this.reason, required this.matchedKey});

  String get sourceLabel => reason.sourceLabel;
}

@immutable
class AiBlocklistSnapshot {
  final Set<String> normalizedArtistNames;
  final Set<String> youtubeChannelIds;
  final Set<String> youtubeHandles;
  final Set<String> compactHandles;
  final DateTime? fetchedAt;
  final int sourceEntryCount;

  const AiBlocklistSnapshot({
    this.normalizedArtistNames = const <String>{},
    this.youtubeChannelIds = const <String>{},
    this.youtubeHandles = const <String>{},
    this.compactHandles = const <String>{},
    this.fetchedAt,
    this.sourceEntryCount = 0,
  });

  factory AiBlocklistSnapshot.empty() => const AiBlocklistSnapshot();

  bool get isEmpty =>
      normalizedArtistNames.isEmpty &&
      youtubeChannelIds.isEmpty &&
      youtubeHandles.isEmpty;

  int get totalKeys =>
      normalizedArtistNames.length +
      youtubeChannelIds.length +
      youtubeHandles.length;

  AiBlocklistSnapshot merge(AiBlocklistSnapshot other) {
    final DateTime? newest;
    if (fetchedAt == null) {
      newest = other.fetchedAt;
    } else if (other.fetchedAt == null) {
      newest = fetchedAt;
    } else {
      newest = fetchedAt!.isAfter(other.fetchedAt!)
          ? fetchedAt
          : other.fetchedAt;
    }
    return AiBlocklistSnapshot(
      normalizedArtistNames: <String>{
        ...normalizedArtistNames,
        ...other.normalizedArtistNames,
      },
      youtubeChannelIds: <String>{
        ...youtubeChannelIds,
        ...other.youtubeChannelIds,
      },
      youtubeHandles: <String>{...youtubeHandles, ...other.youtubeHandles},
      compactHandles: <String>{...compactHandles, ...other.compactHandles},
      fetchedAt: newest,
      sourceEntryCount: sourceEntryCount + other.sourceEntryCount,
    );
  }

  AiMusicMatch? matchArtist(String artist, {String? artistId}) {
    if (isEmpty) return null;
    if (artistId != null && artistId.trim().isNotEmpty) {
      final cid = AiBlocklistNormalizer.normalizeYoutubeChannelId(artistId);
      if (cid != null && youtubeChannelIds.contains(cid)) {
        return AiMusicMatch(
          reason: AiMatchReason.aiSListChannelId,
          matchedKey: cid,
        );
      }
      final handle = AiBlocklistNormalizer.normalizeYoutubeHandle(artistId);
      if (handle != null && youtubeHandles.contains(handle)) {
        return AiMusicMatch(
          reason: AiMatchReason.aiSListHandle,
          matchedKey: '@$handle',
        );
      }
    }

    for (final candidate in AiBlocklistNormalizer.extractArtistCandidates(
      artist,
    )) {
      final cid = AiBlocklistNormalizer.normalizeYoutubeChannelId(candidate);
      if (cid != null && youtubeChannelIds.contains(cid)) {
        return AiMusicMatch(
          reason: AiMatchReason.aiSListChannelId,
          matchedKey: cid,
        );
      }
      final normName = AiBlocklistNormalizer.normalizeArtistName(candidate);
      if (normName != null && normalizedArtistNames.contains(normName)) {
        return AiMusicMatch(
          reason: AiMatchReason.soulOverAiArtist,
          matchedKey: normName,
        );
      }
      final handle = AiBlocklistNormalizer.normalizeYoutubeHandle(candidate);
      if (handle != null && youtubeHandles.contains(handle)) {
        return AiMusicMatch(
          reason: AiMatchReason.aiSListHandle,
          matchedKey: '@$handle',
        );
      }
      final compact = AiBlocklistNormalizer.compactHandleKey(candidate);
      if (compact != null && compactHandles.contains(compact)) {
        return AiMusicMatch(
          reason: AiMatchReason.aiSListHandle,
          matchedKey: compact,
        );
      }
    }
    return null;
  }

  AiMusicMatch? matchTrack(TrackInfo track) {
    final direct = matchArtist(track.artist, artistId: track.artistId);
    if (direct != null) return direct;
    final albumArtist = track.albumArtist?.trim();
    if (albumArtist != null && albumArtist.isNotEmpty) {
      return matchArtist(albumArtist, artistId: track.artistId);
    }
    return null;
  }

  AiMusicMatch? matchMetadata(TrackMetadata meta) {
    final direct = matchArtist(meta.artist, artistId: meta.artistId);
    if (direct != null) return direct;
    if (meta.primaryArtist.trim().isNotEmpty &&
        meta.primaryArtist != meta.artist) {
      return matchArtist(meta.primaryArtist, artistId: meta.artistId);
    }
    return null;
  }

  static AiBlocklistSnapshot parseSoulOverAiJson(
    String rawJson, {
    DateTime? fetchedAt,
  }) {
    if (rawJson.trim().isEmpty) return AiBlocklistSnapshot.empty();
    final decoded = jsonDecode(rawJson);
    final List<dynamic> rows;
    if (decoded is List) {
      rows = decoded;
    } else if (decoded is Map) {
      rows =
          (decoded['artists'] ?? decoded['data'] ?? decoded['items'])
              as List<dynamic>? ??
          const <dynamic>[];
    } else {
      rows = const <dynamic>[];
    }

    final names = <String>{};
    final cids = <String>{};
    final handles = <String>{};
    final compacts = <String>{};
    var count = 0;

    void ingestUrlOrToken(String raw) {
      final cid = AiBlocklistNormalizer.normalizeYoutubeChannelId(raw);
      if (cid != null) cids.add(cid);
      if (raw.contains('youtube.com/@') || raw.trim().startsWith('@')) {
        final h = AiBlocklistNormalizer.normalizeYoutubeHandle(raw);
        if (h != null) {
          handles.add(h);
          final c = AiBlocklistNormalizer.compactHandleKey(h);
          if (c != null) compacts.add(c);
        }
      }
    }

    for (final entry in rows) {
      if (entry is! Map) continue;
      count++;
      final name = entry['name']?.toString() ?? '';
      final norm = AiBlocklistNormalizer.normalizeArtistName(name);
      if (norm != null) names.add(norm);
      for (final aliasKey in const ['aliases', 'otherNames', 'other_names']) {
        final aliases = entry[aliasKey];
        if (aliases is List) {
          for (final a in aliases) {
            final an = AiBlocklistNormalizer.normalizeArtistName(
              a?.toString() ?? '',
            );
            if (an != null) names.add(an);
          }
        }
      }
      for (final field in const [
        'youtube',
        'youtubeId',
        'youtubeChannelId',
        'youtube_channel_id',
        'youtubeHandle',
      ]) {
        final v = entry[field]?.toString();
        if (v != null && v.trim().isNotEmpty) ingestUrlOrToken(v);
      }
      for (final listKey in const ['links', 'sources']) {
        final list = entry[listKey];
        if (list is List) {
          for (final u in list) {
            if (u != null) ingestUrlOrToken(u.toString());
          }
        }
      }
    }

    return AiBlocklistSnapshot(
      normalizedArtistNames: Set<String>.unmodifiable(names),
      youtubeChannelIds: Set<String>.unmodifiable(cids),
      youtubeHandles: Set<String>.unmodifiable(handles),
      compactHandles: Set<String>.unmodifiable(compacts),
      fetchedAt: fetchedAt,
      sourceEntryCount: count,
    );
  }

  static AiBlocklistSnapshot parseAiSListPayload(
    String rawText, {
    DateTime? fetchedAt,
  }) {
    final trimmed = rawText.trim();
    if (trimmed.isEmpty) return AiBlocklistSnapshot.empty();

    final cids = <String>{};
    final handles = <String>{};
    final compacts = <String>{};
    final names = <String>{};
    var count = 0;

    void ingestToken(String raw) {
      final token = raw.trim();
      if (token.isEmpty ||
          token.startsWith('#') ||
          token.startsWith('//') ||
          token.startsWith('!')) {
        return;
      }
      count++;
      final cid = AiBlocklistNormalizer.normalizeYoutubeChannelId(token);
      if (cid != null) {
        cids.add(cid);
        return;
      }
      final h = AiBlocklistNormalizer.normalizeYoutubeHandle(token);
      if (h != null) {
        handles.add(h);
        final c = AiBlocklistNormalizer.compactHandleKey(h);
        if (c != null) compacts.add(c);
      }
    }

    if (trimmed.startsWith('[') || trimmed.startsWith('{')) {
      try {
        final decoded = jsonDecode(trimmed);
        final List<dynamic> items;
        if (decoded is List) {
          items = decoded;
        } else if (decoded is Map) {
          items =
              (decoded['channels'] ??
                      decoded['handles'] ??
                      decoded['blocklist'] ??
                      decoded['list'] ??
                      decoded['items'] ??
                      const <dynamic>[])
                  as List<dynamic>;
        } else {
          items = const <dynamic>[];
        }
        for (final entry in items) {
          if (entry is String) {
            ingestToken(entry);
          } else if (entry is Map) {
            for (final k in const [
              'channelId',
              'channel_id',
              'id',
              'handle',
              'url',
            ]) {
              final v = entry[k]?.toString();
              if (v != null && v.trim().isNotEmpty) ingestToken(v);
            }
            final name = entry['name']?.toString() ?? '';
            final norm = AiBlocklistNormalizer.normalizeArtistName(name);
            if (norm != null) names.add(norm);
          }
        }
        return AiBlocklistSnapshot(
          normalizedArtistNames: Set<String>.unmodifiable(names),
          youtubeChannelIds: Set<String>.unmodifiable(cids),
          youtubeHandles: Set<String>.unmodifiable(handles),
          compactHandles: Set<String>.unmodifiable(compacts),
          fetchedAt: fetchedAt,
          sourceEntryCount: count,
        );
      } catch (_) {
        // Fall back to line-oriented parser if text merely starts with `[` / `{`.
      }
    }

    for (final line in trimmed.split(RegExp(r'\r?\n'))) {
      final cleanLine = line.trim();
      if (cleanLine.isEmpty ||
          cleanLine.startsWith('#') ||
          cleanLine.startsWith('//') ||
          cleanLine.startsWith('!')) {
        continue;
      }
      final firstField = cleanLine.contains(',')
          ? cleanLine.split(',').first.trim()
          : cleanLine;
      ingestToken(firstField);
    }

    return AiBlocklistSnapshot(
      normalizedArtistNames: Set<String>.unmodifiable(names),
      youtubeChannelIds: Set<String>.unmodifiable(cids),
      youtubeHandles: Set<String>.unmodifiable(handles),
      compactHandles: Set<String>.unmodifiable(compacts),
      fetchedAt: fetchedAt,
      sourceEntryCount: count,
    );
  }

  Map<String, dynamic> toJson() => <String, dynamic>{
    'version': 1,
    'fetched_at': fetchedAt?.toUtc().toIso8601String(),
    'source_entry_count': sourceEntryCount,
    'artist_names': normalizedArtistNames.toList(growable: false),
    'youtube_channel_ids': youtubeChannelIds.toList(growable: false),
    'youtube_handles': youtubeHandles.toList(growable: false),
    'compact_handles': compactHandles.toList(growable: false),
  };

  factory AiBlocklistSnapshot.fromJson(Map<String, dynamic> json) {
    Set<String> readSet(String key) {
      final raw = json[key];
      if (raw is! List) return const <String>{};
      return Set<String>.unmodifiable(
        raw
            .map((e) => e?.toString().trim() ?? '')
            .where((s) => s.isNotEmpty),
      );
    }

    final rawFetched = json['fetched_at']?.toString();
    return AiBlocklistSnapshot(
      normalizedArtistNames: readSet('artist_names'),
      youtubeChannelIds: readSet('youtube_channel_ids'),
      youtubeHandles: readSet('youtube_handles'),
      compactHandles: readSet('compact_handles'),
      fetchedAt: rawFetched != null && rawFetched.isNotEmpty
          ? DateTime.tryParse(rawFetched)?.toUtc()
          : null,
      sourceEntryCount: (json['source_entry_count'] as num?)?.toInt() ?? 0,
    );
  }
}
