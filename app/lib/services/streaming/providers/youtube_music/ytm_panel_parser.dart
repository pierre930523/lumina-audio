part of '../youtube_music_provider.dart';

final RegExp _ytmYearSegmentRegex = RegExp(r'^\d{4}$');
final RegExp _ytmViewPlayCountRegex = RegExp(
  r'^(?:(?:no|\d[\d,.]*(?:\s*[KMBkmb萬億万억])?)\s*(?:views?|plays?|watching|listens?|次觀看|次播放|次观看|次收聽|回視聴|回再生)|(?:觀看次數|播放次數|观看次数|播放次数)\s*[:：]?\s*[\d,.]+\s*[KMBkmb萬億万억]?\s*(?:次)?)$',
  caseSensitive: false,
);
final RegExp _ytmRelativeTimeRegex = RegExp(
  r'^(?:\d+\s+(?:second|minute|hour|day|week|month|year)s?\s+ago|\d+\s*(?:秒|分鐘|小時|天|週|個月|年)前)$',
  caseSensitive: false,
);

typedef _PanelEntry = ({Map<String, dynamic> map, bool isWrapper});

List<_PanelEntry> _collectPlaylistPanelEntries(Map<String, dynamic> root) {
  final entries = <_PanelEntry>[];
  for (final key in const <String>[
    'playlistPanelRenderer',
    'playlistPanelContinuation',
  ]) {
    for (final panel in _collectMapsByKey(root, key)) {
      final contents = panel['contents'];
      if (contents is! List) continue;
      for (final rawItem in contents) {
        if (rawItem is! Map) continue;
        final wrapper = rawItem['playlistPanelVideoWrapperRenderer'];
        if (wrapper is Map) {
          entries.add((
            map: Map<String, dynamic>.from(wrapper),
            isWrapper: true,
          ));
          continue;
        }
        final renderer = rawItem['playlistPanelVideoRenderer'];
        if (renderer is Map) {
          entries.add((
            map: Map<String, dynamic>.from(renderer),
            isWrapper: false,
          ));
        }
      }
    }
  }
  if (entries.isNotEmpty) return entries;

  // Fallback for simplified fixtures without playlistPanelRenderer/playlistPanelContinuation.
  void walk(dynamic current) {
    if (current is Map) {
      String? skipKey;
      final wrapper = current['playlistPanelVideoWrapperRenderer'];
      final renderer = current['playlistPanelVideoRenderer'];
      if (wrapper is Map) {
        entries.add((map: Map<String, dynamic>.from(wrapper), isWrapper: true));
        skipKey = 'playlistPanelVideoWrapperRenderer';
      } else if (renderer is Map) {
        entries.add((
          map: Map<String, dynamic>.from(renderer),
          isWrapper: false,
        ));
        skipKey = 'playlistPanelVideoRenderer';
      }
      for (final entry in current.entries) {
        if (entry.key == skipKey) continue;
        walk(entry.value);
      }
    } else if (current is List) {
      for (final item in current) {
        walk(item);
      }
    }
  }

  walk(root);
  return entries;
}

List<({String videoId, Map<String, dynamic> item})> _collectWrapperCandidates(
  Map<String, dynamic> wrapper,
) {
  final candidates = <({String videoId, Map<String, dynamic> item})>[];

  void addIfValid(dynamic rawRenderer) {
    if (rawRenderer is! Map) return;
    final renderer = Map<String, dynamic>.from(rawRenderer);
    final videoId = renderer['videoId']?.toString().trim() ?? '';
    if (videoId.isNotEmpty) {
      candidates.add((videoId: videoId, item: renderer));
    }
  }

  final primary = wrapper['primaryRenderer'];
  if (primary is Map) {
    addIfValid(primary['playlistPanelVideoRenderer']);
  }
  final counterparts = wrapper['counterpart'];
  if (counterparts is List) {
    for (final entry in counterparts) {
      if (entry is! Map) continue;
      final counterpartRenderer = entry['counterpartRenderer'];
      if (counterpartRenderer is Map) {
        addIfValid(counterpartRenderer['playlistPanelVideoRenderer']);
      }
    }
  }
  return candidates;
}

List<Map<String, dynamic>> _selectPanelVideoRenderers(
  Map<String, dynamic> root, {
  String? seedVideoId,
  required Set<String> seenVideoIds,
  List<Map<String, dynamic>>? seedCounterpartRenderers,
  bool preferAudioOnly = true,
}) {
  final trimmedSeed = seedVideoId?.trim() ?? '';
  final normalizedSeed = trimmedSeed.isNotEmpty
      ? (_extractCandidateVideoId(trimmedSeed) ?? trimmedSeed)
      : '';

  final selected = <Map<String, dynamic>>[];
  for (final entry in _collectPlaylistPanelEntries(root)) {
    if (entry.isWrapper) {
      final candidates = _collectWrapperCandidates(entry.map);
      if (candidates.isEmpty) continue;
      final hitsSeed =
          normalizedSeed.isNotEmpty &&
          candidates.any((c) => c.videoId == normalizedSeed);
      final alreadySeen = candidates.any((c) => seenVideoIds.contains(c.videoId));
      if (hitsSeed || alreadySeen) {
        if (hitsSeed && seedCounterpartRenderers != null) {
          for (final c in candidates) {
            if (c.videoId != normalizedSeed ||
                _extractMusicVideoType(c.item) == _ytmMusicVideoTypeAtv) {
              seedCounterpartRenderers.add(c.item);
            }
          }
        }
        for (final c in candidates) {
          seenVideoIds.add(c.videoId);
        }
        continue;
      }
      final winner = preferAudioOnly
          ? candidates.firstWhere(
              (c) => _extractMusicVideoType(c.item) == _ytmMusicVideoTypeAtv,
              orElse: () => candidates.first,
            )
          : candidates.first;
      for (final c in candidates) {
        seenVideoIds.add(c.videoId);
      }
      selected.add(winner.item);
    } else {
      final videoId = entry.map['videoId']?.toString().trim() ?? '';
      if (videoId.isEmpty) continue;
      if (normalizedSeed.isNotEmpty && videoId == normalizedSeed) {
        seenVideoIds.add(videoId);
        continue;
      }
      if (seenVideoIds.add(videoId)) {
        selected.add(entry.map);
      }
    }
  }
  return selected;
}

List<TrackMetadata> _rankRadioCandidatesByVideoType(
  List<({TrackMetadata track, String? musicVideoType})> items,
  int limit, {
  bool preferAudioOnly = true,
}) {
  if (!preferAudioOnly) {
    final ordered = items.map((e) => e.track);
    return (limit > 0 ? ordered.take(limit) : ordered).toList(growable: false);
  }
  final atv = <TrackMetadata>[];
  final unknown = <TrackMetadata>[];
  final video = <TrackMetadata>[];

  for (final entry in items) {
    final type = entry.musicVideoType?.trim().toUpperCase();
    if (type == _ytmMusicVideoTypeAtv) {
      atv.add(entry.track);
    } else if (type == _ytmMusicVideoTypeOmv ||
        type == _ytmMusicVideoTypeUgc) {
      video.add(entry.track);
    } else {
      unknown.add(entry.track);
    }
  }

  if (limit > 0) {
    if (atv.length >= limit) {
      return atv.take(limit).toList(growable: false);
    }
    return <TrackMetadata>[...atv, ...unknown, ...video]
        .take(limit)
        .toList(growable: false);
  }
  return <TrackMetadata>[...atv, ...unknown, ...video];
}

extension _YtmPanelParser on YouTubeMusicProvider {
  ({String artist, String album}) _parsePlaylistPanelByline(
    Map<String, dynamic> item,
  ) {
    final longObj = item['longBylineText'];
    final shortObj = item['shortBylineText'];
    final longRaw = _extractInnerTubeText(longObj)?.trim() ?? '';
    final primaryObj = longRaw.isNotEmpty ? longObj : shortObj;

    final segments = <({String text, bool isArtist, bool isAlbum})>[];
    if (primaryObj is Map && primaryObj['runs'] is List) {
      final buf = StringBuffer();
      var isArtist = false;
      var isAlbum = false;

      void flushSegment() {
        final text = buf.toString().trim();
        buf.clear();
        if (text.isNotEmpty) {
          segments.add((text: text, isArtist: isArtist, isAlbum: isAlbum));
        }
        isArtist = false;
        isAlbum = false;
      }

      for (final rawRun in primaryObj['runs'] as List) {
        if (rawRun is! Map) continue;
        final run = Map<String, dynamic>.from(rawRun);
        final rawText = run['text']?.toString() ?? '';
        if (rawText.isEmpty) continue;
        final pageType = _extractPageType(run);
        final browseId = _extractBrowseId(run['navigationEndpoint'])?.trim();
        final runIsArtist =
            pageType == 'MUSIC_PAGE_TYPE_ARTIST' ||
            pageType == 'MUSIC_PAGE_TYPE_USER_CHANNEL';
        final runIsAlbum =
            pageType == 'MUSIC_PAGE_TYPE_ALBUM' ||
            (browseId != null && browseId.startsWith('MPREb_'));

        if (rawText.contains('•') || rawText.contains('·')) {
          final parts = rawText.split(RegExp(r'[•·]'));
          for (var i = 0; i < parts.length; i++) {
            final part = parts[i];
            if (part.trim().isNotEmpty) {
              buf.write(part);
              if (parts.length == 1) {
                isArtist = isArtist || runIsArtist;
                isAlbum = isAlbum || runIsAlbum;
              }
            }
            if (i < parts.length - 1) {
              flushSegment();
            }
          }
        } else {
          buf.write(rawText);
          isArtist = isArtist || runIsArtist;
          isAlbum = isAlbum || runIsAlbum;
        }
      }
      flushSegment();
    } else {
      final rawText = _extractInnerTubeText(primaryObj)?.trim() ?? '';
      if (rawText.isNotEmpty) {
        for (final part in rawText.split(RegExp(r'\s*[•·]\s*'))) {
          final trimmed = part.trim();
          if (trimmed.isNotEmpty) {
            segments.add((text: trimmed, isArtist: false, isAlbum: false));
          }
        }
      }
    }

    if (segments.isEmpty) {
      return (artist: '未知藝術家', album: 'YouTube Music Radio');
    }

    var artistIndex = segments.indexWhere((s) => s.isArtist);
    if (artistIndex < 0) {
      artistIndex = 0;
    }
    final artist = segments[artistIndex].text;

    String? album;
    final taggedAlbumIndex = segments.indexWhere(
      (s) => s.isAlbum && !s.isArtist,
    );
    if (taggedAlbumIndex >= 0 && taggedAlbumIndex != artistIndex) {
      album = segments[taggedAlbumIndex].text;
    } else {
      bool isMetadataNoise(String text) {
        if (text.toLowerCase() == artist.toLowerCase()) return true;
        if (_looksLikeDuration(text)) return true;
        if (_ytmYearSegmentRegex.hasMatch(text)) return true;
        if (_ytmViewPlayCountRegex.hasMatch(text)) return true;
        if (_ytmRelativeTimeRegex.hasMatch(text)) return true;
        return false;
      }

      for (var i = artistIndex + 1; i < segments.length; i++) {
        final seg = segments[i];
        if (seg.isArtist) continue;
        if (!isMetadataNoise(seg.text)) {
          album = seg.text;
          break;
        }
      }
    }

    return (
      artist: artist.isNotEmpty ? artist : '未知藝術家',
      album: (album != null && album.isNotEmpty)
          ? album
          : 'YouTube Music Radio',
    );
  }

  TrackInfo? _buildPanelTrackInfo(
    Map<String, dynamic> item,
    String? resolvedFallback,
  ) {
    final videoId = item['videoId']?.toString().trim() ?? '';
    if (videoId.isEmpty) return null;
    final rawTitle = _extractInnerTubeText(item['title'])?.trim();
    final title = (rawTitle != null && rawTitle.isNotEmpty)
        ? rawTitle
        : '未命名曲目';
    final byline = _parsePlaylistPanelByline(item);
    final lengthText = _extractInnerTubeText(item['lengthText']) ?? '';
    final duration = _looksLikeDuration(lengthText)
        ? _parseDuration(lengthText)
        : Duration.zero;
    final coverUrl = _extractThumbnailUrl(item['thumbnail']) ??
        _extractThumbnailUrl(item['thumbnailRenderer']) ??
        resolvedFallback ??
        upgradeStreamingCoverUrl(
          'https://i.ytimg.com/vi/$videoId/hqdefault.jpg',
          targetSize: 1200,
        );
    return TrackInfo(
      id: 'ytm:$videoId',
      title: title,
      artist: byline.artist,
      album: byline.album,
      duration: duration,
      albumArtUrl: coverUrl,
      coverUrl: coverUrl,
      format: const AudioFormat(
        codec: AudioCodec.opus,
        sampleRateHz: 48000,
        bitDepth: 16,
        channels: 2,
      ),
      providerName: 'YouTube Music',
    );
  }

  List<_YtmParsedTrack> _parsePlaylistPanelTracksWithVideoType(
    Map<String, dynamic> root, {
    String? fallbackCoverUrl,
    String? seedVideoId,
    Set<String>? seenVideoIds,
    List<TrackInfo>? seedCounterpartTracks,
    bool preferAudioOnly = true,
  }) {
    final resolvedFallback =
        BaseStreamingProvider.upgradeCoverUrl(
          fallbackCoverUrl,
          targetSize: 1200,
        ) ??
        _extractRootFallbackThumbnail(root);
    final seen = seenVideoIds ?? <String>{};
    final counterpartRenderers = seedCounterpartTracks != null
        ? <Map<String, dynamic>>[]
        : null;
    final items = _selectPanelVideoRenderers(
      root,
      seedVideoId: seedVideoId,
      seenVideoIds: seen,
      seedCounterpartRenderers: counterpartRenderers,
      preferAudioOnly: preferAudioOnly,
    );
    if (seedCounterpartTracks != null && counterpartRenderers != null) {
      for (final raw in counterpartRenderers) {
        final track = _buildPanelTrackInfo(raw, resolvedFallback);
        if (track != null) {
          seedCounterpartTracks.add(track);
        }
      }
    }
    final tracks = <_YtmParsedTrack>[];
    for (final item in items) {
      final track = _buildPanelTrackInfo(item, resolvedFallback);
      if (track == null) continue;
      tracks.add((track: track, musicVideoType: _extractMusicVideoType(item)));
    }
    return tracks;
  }

  List<TrackInfo> _parsePlaylistPanelTracks(
    Map<String, dynamic> root, {
    String? fallbackCoverUrl,
    String? seedVideoId,
    Set<String>? seenVideoIds,
  }) {
    return _parsePlaylistPanelTracksWithVideoType(
      root,
      fallbackCoverUrl: fallbackCoverUrl,
      seedVideoId: seedVideoId,
      seenVideoIds: seenVideoIds,
    ).map((e) => e.track).toList(growable: false);
  }
}
