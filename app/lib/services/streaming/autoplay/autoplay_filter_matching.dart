part of '../autoplay_filter.dart';

const Set<String> _placeholderAlbumNames = <String>{
  '',
  'youtube music',
  'youtube music radio',
  'unknown album',
  '未知專輯',
  '未知专辑',
};

final RegExp _cjkCharRegex = RegExp(
  r'[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\uac00-\ud7af]',
);

final RegExp _channelLabelAsciiRegex = RegExp(
  r'\b(?:records?|recordings?|music|entertainment|labels?|official|channel|'
  r'studios?|media|vevo|sony|warner|universal|avex|bmg|emi|hybe|smtown|jyp|'
  r'yg|1thek|bighit)\b',
  caseSensitive: false,
);

final RegExp _channelLabelCjkRegex = RegExp(
  r'(?:唱片|音樂|音乐|娛樂|娱乐|官方|頻道|频道|影音|滾石|杰威爾|相信音樂|'
  r'華研|環球|索尼|華納|福茂|愛貝克思)',
);

final RegExp _topicSuffixRegex = RegExp(r'\s*[-–—]\s*topic$', caseSensitive: false);
final RegExp _vevoSuffixRegex = RegExp(r'vevo$', caseSensitive: false);
final RegExp _artistChannelSuffixRegex = RegExp(
  r'(?:\s*[-–—]\s*topic|\s*official|\s*vevo|\s*music|\s*channel)+$',
  caseSensitive: false,
);

final RegExp _mvTitleMarkerRegex = RegExp(
  r'(?:\b(?:official\s+(?:(?:music|lyric)\s+)?(?:video|m/?v)|'
  r'(?:music|lyric)\s+video|m/?v|4k|hd|hq)\b|'
  r'官方\s*m/?v|公式\s*m/?v|官方版|正式版|音樂錄影帶|音乐录影带|歌詞版|歌词版)',
  caseSensitive: false,
);

/// Computes the 3-layer deduplication fingerprint tokens for a [TrackMetadata]:
/// 1. `(providerId, trackId)`
/// 2. normalized `isrc`
/// 3. `normalizedTitle::normalizedPrimaryArtist`
Set<String> _fingerprintsForTrack(TrackMetadata track) {
  final keys = <String>{};

  final pid = track.providerId.trim().toLowerCase();
  final tid = track.trackId.trim();
  if (pid.isNotEmpty && tid.isNotEmpty) {
    keys.add('id:$pid::$tid');
  }

  final isrc = TrackMatcher.normalizeIsrc(track.isrc);
  if (isrc != null) {
    keys.add('isrc:$isrc');
  }

  final rawPrimary = track.primaryArtist.trim().isNotEmpty
      ? track.primaryArtist
      : TrackMatcher.extractPrimaryArtist(track.artist);
  final normTitle = TrackMatcher.normalizeTitleForMatching(
    track.title,
    primaryArtist: rawPrimary,
  );
  final normArtist = TrackMatcher.normalizeArtistForMatching(
    TrackMatcher.extractPrimaryArtist(rawPrimary),
  );
  if (normTitle.isNotEmpty && normArtist.isNotEmpty) {
    keys.add('ta:$normTitle::$normArtist');
  }

  return keys;
}

String _normalizedPrimaryArtistOf(TrackMetadata track) {
  final rawPrimary = track.primaryArtist.trim().isNotEmpty
      ? track.primaryArtist
      : TrackMatcher.extractPrimaryArtist(track.artist);
  return TrackMatcher.normalizeArtistForMatching(
    TrackMatcher.extractPrimaryArtist(rawPrimary),
  );
}

String _normalizedAlbumKeyOf(TrackMetadata track) {
  final folded = TrackMatcher.normalizeWidthAndCase(track.album).trim();
  if (_placeholderAlbumNames.contains(folded)) return '';
  final norm = TrackMatcher.normalizeTitleForMatching(track.album);
  if (norm.isNotEmpty) return norm;
  return TrackMatcher.normalizeArtistForMatching(track.album);
}

String _compactTitle(String normalized) => normalized.replaceAll(' ', '');

bool _isVevoOrLabelChannel(String rawArtist) {
  final folded = TrackMatcher.normalizeWidthAndCase(rawArtist).trim();
  if (folded.isEmpty) return false;
  if (_topicSuffixRegex.hasMatch(folded) || _vevoSuffixRegex.hasMatch(folded)) {
    return true;
  }
  return _channelLabelAsciiRegex.hasMatch(folded) ||
      _channelLabelCjkRegex.hasMatch(folded);
}

String _stripChannelNoise(String rawArtist) {
  final folded = TrackMatcher.normalizeWidthAndCase(rawArtist).trim();
  final stripped = folded.replaceFirst(_artistChannelSuffixRegex, '').trim();
  return TrackMatcher.normalizeArtistForMatching(stripped).replaceAll(' ', '');
}

bool _isArtistRelated(TrackMetadata a, TrackMetadata b) {
  final rawA = a.primaryArtist.trim().isNotEmpty ? a.primaryArtist : a.artist;
  final rawB = b.primaryArtist.trim().isNotEmpty ? b.primaryArtist : b.artist;
  final strippedA = _stripChannelNoise(rawA);
  final strippedB = _stripChannelNoise(rawB);
  if (strippedA.isEmpty || strippedB.isEmpty) return false;
  if (strippedA == strippedB) return true;
  if (strippedA.length >= 4 && strippedB.length >= 4) {
    return TrackMatcher.similarity(strippedA, strippedB) >= 0.85;
  }
  return false;
}

bool _hasMvTitleMarker(String rawTitle) {
  final folded = TrackMatcher.normalizeWidthAndCase(rawTitle);
  return folded.isNotEmpty && _mvTitleMarkerRegex.hasMatch(folded);
}

bool _containsTokenOrCjk(String haystack, String needle) {
  if (haystack.isEmpty || needle.isEmpty) return false;
  if (_cjkCharRegex.hasMatch(needle)) {
    return haystack.contains(needle);
  }
  final escaped = RegExp.escape(needle);
  return RegExp('(^|\\s)$escaped(\\s|\$)', caseSensitive: false)
      .hasMatch(haystack);
}

bool _containsWholeToken(String haystack, String needle) {
  if (haystack.isEmpty || needle.isEmpty) return false;
  final tokens = haystack.split(' ').where((t) => t.isNotEmpty);
  return tokens.contains(needle);
}

bool _hasEmbeddedArtistAndTitle(
  TrackMetadata container,
  TrackMetadata item,
) {
  final itemRawArtist = item.primaryArtist.trim().isNotEmpty
      ? item.primaryArtist
      : TrackMatcher.extractPrimaryArtist(item.artist);
  final itemArtist = TrackMatcher.normalizeArtistForMatching(
    TrackMatcher.extractPrimaryArtist(itemRawArtist),
  );
  final itemTitle = TrackMatcher.normalizeTitleForMatching(
    item.title,
    primaryArtist: itemRawArtist,
  );
  final itemArtistCompact = _compactTitle(itemArtist);
  final itemTitleCompact = _compactTitle(itemTitle);
  if (itemArtistCompact.length < 2 || itemTitleCompact.isEmpty) return false;

  final containerRawArtist = container.primaryArtist.trim().isNotEmpty
      ? container.primaryArtist
      : TrackMatcher.extractPrimaryArtist(container.artist);
  final containerNormTitle = TrackMatcher.normalizeTitleForMatching(
    container.title,
    primaryArtist: containerRawArtist,
  );
  final containerFullTitle = TrackMatcher.normalizeArtistForMatching(
    container.title,
  );

  if (!_containsTokenOrCjk(containerFullTitle, itemArtist)) return false;

  if (itemTitleCompact.length <= 3) {
    return containerNormTitle == itemTitle ||
        _containsWholeToken(containerFullTitle, itemTitle);
  }
  return containerNormTitle == itemTitle ||
      TrackMatcher.similarity(containerNormTitle, itemTitle) >= 0.85 ||
      _containsTokenOrCjk(containerFullTitle, itemTitle);
}

/// Conservative cross-channel / MV fuzzy duplicate detector applied only after
/// the exact 3-layer fingerprint misses.
bool _isLikelySameTrackFuzzy(TrackMetadata candidate, TrackMetadata reference) {
  final candRawArtist = candidate.primaryArtist.trim().isNotEmpty
      ? candidate.primaryArtist
      : TrackMatcher.extractPrimaryArtist(candidate.artist);
  final refRawArtist = reference.primaryArtist.trim().isNotEmpty
      ? reference.primaryArtist
      : TrackMatcher.extractPrimaryArtist(reference.artist);

  final candNormTitle = TrackMatcher.normalizeTitleForMatching(
    candidate.title,
    primaryArtist: candRawArtist,
  );
  final refNormTitle = TrackMatcher.normalizeTitleForMatching(
    reference.title,
    primaryArtist: refRawArtist,
  );
  if (candNormTitle.isEmpty || refNormTitle.isEmpty) return false;

  final hasBothDurations = candidate.durationMs > 0 && reference.durationMs > 0;
  final durationDelta = hasBothDurations
      ? (candidate.durationMs - reference.durationMs).abs()
      : 0;

  // Rule A: Embedded "artist + song title" in either direction.
  if ((!hasBothDurations || durationDelta <= 45000) &&
      (_hasEmbeddedArtistAndTitle(candidate, reference) ||
          _hasEmbeddedArtistAndTitle(reference, candidate))) {
    return true;
  }

  final candCompactLen = _compactTitle(candNormTitle).length;
  final refCompactLen = _compactTitle(refNormTitle).length;
  final minCompactLen = candCompactLen < refCompactLen
      ? candCompactLen
      : refCompactLen;

  // Rule B: Related artist (e.g. "Queen" vs "QueenVEVO" or "Artist - Topic").
  if (_isArtistRelated(candidate, reference)) {
    if (hasBothDurations && durationDelta > 20000) return false;
    if (minCompactLen <= 3) {
      return candNormTitle == refNormTitle;
    }
    return candNormTitle == refNormTitle ||
        TrackMatcher.similarity(candNormTitle, refNormTitle) >= 0.88;
  }

  // Rule C: VEVO / record label / official channel or MV title marker across
  // different channel names. Never fires on short titles (<= 3 chars).
  if (minCompactLen < 4) return false;
  final hasMvOrLabel = _isVevoOrLabelChannel(candidate.artist) ||
      _isVevoOrLabelChannel(reference.artist) ||
      _hasMvTitleMarker(candidate.title) ||
      _hasMvTitleMarker(reference.title);
  if (!hasMvOrLabel) return false;

  if (hasBothDurations) {
    if (durationDelta > 15000) return false;
    if (minCompactLen <= 5) {
      return candNormTitle == refNormTitle;
    }
    return candNormTitle == refNormTitle ||
        TrackMatcher.similarity(candNormTitle, refNormTitle) >= 0.88;
  }

  return minCompactLen >= 6 && candNormTitle == refNormTitle;
}
