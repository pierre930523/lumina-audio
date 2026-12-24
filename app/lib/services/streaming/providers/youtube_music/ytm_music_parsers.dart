part of '../youtube_music_provider.dart';

extension _YtmMusicParsers on YouTubeMusicProvider {
  String _extractVideoId(TrackInfo track) =>
      _ytmExtractCleanVideoId(track.id, filePath: track.filePath);

  String _extractSeedVideoId(TrackInfo track) {
    final candidate = _extractCandidateVideoId(track.id) ??
        (track.filePath != null
            ? _extractCandidateVideoId(track.filePath!)
            : null);
    if (candidate == null || candidate.isEmpty) return '';
    if (_classifyNonVideoId(candidate) != null) return '';
    return candidate;
  }

  List<TrackInfo> _parseTracksFromJson(
    Map<String, dynamic> root, {
    String? fallbackCoverUrl,
  }) {
    return _parseTracksFromJsonWithVideoType(
      root,
      fallbackCoverUrl: fallbackCoverUrl,
    ).map((e) => e.track).toList(growable: false);
  }

  List<_YtmParsedTrack> _parseTracksFromJsonWithVideoType(
    Map<String, dynamic> root, {
    String? fallbackCoverUrl,
  }) {
    final resolvedFallback =
        BaseStreamingProvider.upgradeCoverUrl(
          fallbackCoverUrl,
          targetSize: 1200,
        ) ??
        _extractRootFallbackThumbnail(root);
    final items = _collectMapsByKey(root, 'musicResponsiveListItemRenderer');
    final tracks = <_YtmParsedTrack>[];
    final seenIds = <String>{};

    for (final item in items) {
      final videoId = _extractVideoIdFromRenderer(item);
      if (videoId == null || videoId.isEmpty) continue;
      final trackId = 'ytm:$videoId';
      if (!seenIds.add(trackId)) continue;

      final flexCols = item['flexColumns'];
      final title = _extractFlexColumnText(flexCols, 0) ?? '未命名曲目';
      final subRuns = _extractFlexColumnRuns(flexCols, 1);

      var artist = '未知藝術家';
      var album = 'YouTube Music';
      Duration duration = Duration.zero;

      final textParts = <String>[];
      for (final run in subRuns) {
        final text = run['text']?.toString().trim() ?? '';
        if (text.isEmpty || text == '•' || text == '·' || text == '• ') {
          continue;
        }
        final pageType = _extractPageType(run);
        if (pageType == 'MUSIC_PAGE_TYPE_ARTIST') {
          artist = text;
        } else if (pageType == 'MUSIC_PAGE_TYPE_ALBUM') {
          album = text;
        } else if (_looksLikeDuration(text)) {
          duration = _parseDuration(text);
        } else {
          textParts.add(text);
        }
      }

      if (artist == '未知藝術家' && textParts.isNotEmpty) {
        artist = textParts.first;
      }
      if (album == 'YouTube Music' && textParts.length >= 2) {
        album = textParts[1];
      }

      final fixedCols = item['fixedColumns'];
      final fixedDurText = _extractFixedColumnText(fixedCols, 0);
      if (duration == Duration.zero &&
          fixedDurText != null &&
          _looksLikeDuration(fixedDurText)) {
        duration = _parseDuration(fixedDurText);
      }

      final coverUrl = _extractThumbnailUrl(item['thumbnail']) ??
          _extractThumbnailUrl(item['thumbnailRenderer']) ??
          resolvedFallback;

      tracks.add((
        track: TrackInfo(
          id: trackId,
          title: title,
          artist: artist,
          album: album,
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
        ),
        musicVideoType: _extractMusicVideoType(item),
      ));
    }

    return tracks;
  }

  List<StreamingPlaylist> _parsePlaylistsFromJson(Map<String, dynamic> root) {
    final playlists = <StreamingPlaylist>[];
    final seen = <String>{};

    for (final item in _collectMapsByKey(root, 'musicTwoRowItemRenderer')) {
      final browseId = _extractBrowseId(item['navigationEndpoint']);
      final pageType = _extractPageType(item['navigationEndpoint']);
      if (browseId == null || browseId.isEmpty) continue;
      if (pageType != null && pageType != 'MUSIC_PAGE_TYPE_PLAYLIST') continue;
      if (!browseId.startsWith('VL') &&
          !browseId.startsWith('PL') &&
          !browseId.startsWith('RD') &&
          pageType != 'MUSIC_PAGE_TYPE_PLAYLIST') {
        continue;
      }
      if (!seen.add(browseId)) continue;

      final title = _extractInnerTubeText(item['title']) ?? '未命名歌單';
      final subtitle = _extractInnerTubeText(item['subtitle']);
      final coverUrl = _extractThumbnailUrl(item['thumbnailRenderer']);
      playlists.add(
        StreamingPlaylist(
          id: browseId,
          title: title,
          description: subtitle,
          coverUrl: coverUrl,
          providerKind: kind,
        ),
      );
    }

    for (final item
        in _collectMapsByKey(root, 'musicResponsiveListItemRenderer')) {
      final browseId = _extractBrowseId(item['navigationEndpoint']);
      final pageType = _extractPageType(item['navigationEndpoint']);
      if (browseId == null || browseId.isEmpty) continue;
      if (pageType != 'MUSIC_PAGE_TYPE_PLAYLIST' && !browseId.startsWith('VL')) {
        continue;
      }
      if (!seen.add(browseId)) continue;

      final title =
          _extractFlexColumnText(item['flexColumns'], 0) ?? '未命名歌單';
      final coverUrl = _extractThumbnailUrl(item['thumbnail']);
      playlists.add(
        StreamingPlaylist(
          id: browseId,
          title: title,
          coverUrl: coverUrl,
          providerKind: kind,
        ),
      );
    }

    return playlists;
  }

  List<StreamingAlbum> _parseAlbumsFromJson(Map<String, dynamic> root) {
    final albums = <StreamingAlbum>[];
    final seen = <String>{};

    for (final item in _collectMapsByKey(root, 'musicTwoRowItemRenderer')) {
      final browseId = _extractBrowseId(item['navigationEndpoint']);
      final pageType = _extractPageType(item['navigationEndpoint']);
      if (browseId == null || browseId.isEmpty) continue;
      if (pageType != 'MUSIC_PAGE_TYPE_ALBUM' && !browseId.startsWith('MPRE')) {
        continue;
      }
      if (!seen.add(browseId)) continue;

      final title = _extractInnerTubeText(item['title']) ?? '未命名專輯';
      final subtitle = _extractInnerTubeText(item['subtitle']) ?? '';
      final parts = subtitle
          .split(RegExp(r'\s*[•·]\s*'))
          .where((s) => s.isNotEmpty)
          .toList();
      final artist = parts.isNotEmpty ? parts.first : '未知藝術家';
      int? year;
      for (final p in parts) {
        final parsed = int.tryParse(p);
        if (parsed != null && parsed >= 1900 && parsed <= 2100) {
          year = parsed;
        }
      }
      final coverUrl = _extractThumbnailUrl(item['thumbnailRenderer']);
      albums.add(
        StreamingAlbum(
          id: browseId,
          title: title,
          artist: artist,
          year: year,
          coverUrl: coverUrl,
          providerKind: kind,
        ),
      );
    }

    for (final item
        in _collectMapsByKey(root, 'musicResponsiveListItemRenderer')) {
      final browseId = _extractBrowseId(item['navigationEndpoint']);
      final pageType = _extractPageType(item['navigationEndpoint']);
      if (browseId == null || browseId.isEmpty) continue;
      if (pageType != 'MUSIC_PAGE_TYPE_ALBUM' && !browseId.startsWith('MPRE')) {
        continue;
      }
      if (!seen.add(browseId)) continue;

      final title =
          _extractFlexColumnText(item['flexColumns'], 0) ?? '未命名專輯';
      final subRuns = _extractFlexColumnRuns(item['flexColumns'], 1);
      var artist = '未知藝術家';
      int? year;
      for (final run in subRuns) {
        final text = run['text']?.toString().trim() ?? '';
        if (text.isEmpty || text == '•' || text == '·') continue;
        final rt = _extractPageType(run);
        if (rt == 'MUSIC_PAGE_TYPE_ARTIST') {
          artist = text;
        } else {
          final y = int.tryParse(text);
          if (y != null && y >= 1900 && y <= 2100) {
            year = y;
          } else if (artist == '未知藝術家' && text.toLowerCase() != 'album') {
            artist = text;
          }
        }
      }
      albums.add(
        StreamingAlbum(
          id: browseId,
          title: title,
          artist: artist,
          year: year,
          coverUrl: _extractThumbnailUrl(item['thumbnail']),
          providerKind: kind,
        ),
      );
    }

    return albums;
  }
}
