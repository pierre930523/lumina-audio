import '../services/streaming/track_matcher.dart';
import 'recommendation_models.dart';

/// Normalizes artist names, YouTube channel IDs, and YouTube `@handles`
/// while enforcing minimum length and stop-word guards to prevent false positives.
class AiBlocklistNormalizer {
  AiBlocklistNormalizer._();

  static const int minArtistNameLength = 3;
  static const int minCjkArtistNameLength = 2;
  static const int minHandleLength = 4;

  static const Set<String> _stopWords = <String>{
    'various artists',
    'unknown artist',
    'unknown',
    'music',
    'official',
    'topic',
    'artist',
    'artists',
    'band',
    'song',
    'songs',
    'audio',
    'video',
    'channel',
    'ai',
    'dj',
  };

  static final RegExp _topicSuffixRegex = RegExp(
    r'\s*[-–—]\s*topic$',
    caseSensitive: false,
  );
  static final RegExp _youtubeChannelIdRegex = RegExp(
    r'(?:youtube\.com/(?:channel/|c/)|^)(uc[a-z0-9_-]{22})(?:[/?#&\s]|$)',
    caseSensitive: false,
  );
  static final RegExp _youtubeAtUrlRegex = RegExp(
    r'youtube\.com/@([^/?#\s,;]+)',
    caseSensitive: false,
  );
  static final RegExp _cjkRegex = RegExp(
    r'[\u4E00-\u9FFF\u3040-\u30FF\uAC00-\uD7AF]',
  );
  static final RegExp _handleKeepRegex = RegExp(r'[^a-z0-9._-]');
  static final RegExp _compactStripRegex = RegExp(r'[\s._-]+');
  static final RegExp _splitArtistRegex = RegExp(
    r'\s*(?:,|&|×|·|;|、|\s+[xX]\s+|\b(?:feat\.?|ft\.?|featuring)\b)\s*',
    caseSensitive: false,
  );

  static String stripYoutubeTopicSuffix(String raw) {
    return normalizeWidthPreserveCase(
      raw,
    ).replaceFirst(_topicSuffixRegex, '').trim();
  }

  static bool isSafeArtistName(String normalized) {
    final s = normalized.trim();
    if (s.isEmpty || _stopWords.contains(s)) return false;
    final hasCjk = _cjkRegex.hasMatch(s);
    if (hasCjk) {
      final compact = s.replaceAll(RegExp(r'\s+'), '');
      return compact.runes.length >= minCjkArtistNameLength;
    }
    final compact = s.replaceAll(_compactStripRegex, '');
    return compact.length >= minArtistNameLength;
  }

  static String? normalizeArtistName(String raw) {
    final stripped = stripYoutubeTopicSuffix(raw);
    if (stripped.isEmpty) return null;
    final norm = TrackMatcher.normalizeArtistForMatching(stripped);
    return isSafeArtistName(norm) ? norm : null;
  }

  static String? normalizeYoutubeChannelId(String raw) {
    final folded = normalizeWidthPreserveCase(raw).trim();
    if (folded.isEmpty) return null;
    final match = _youtubeChannelIdRegex.firstMatch(folded);
    if (match != null) {
      return match.group(1)!.toLowerCase();
    }
    if (RegExp(r'^uc[a-z0-9_-]{22}$', caseSensitive: false).hasMatch(folded)) {
      return folded.toLowerCase();
    }
    return null;
  }

  static String? normalizeYoutubeHandle(String raw) {
    var s = normalizeWidthPreserveCase(raw).trim();
    if (s.isEmpty ||
        s.startsWith('#') ||
        s.startsWith('//') ||
        s.startsWith('!')) {
      return null;
    }
    if (normalizeYoutubeChannelId(s) != null) return null;

    final urlMatch = _youtubeAtUrlRegex.firstMatch(s);
    if (urlMatch != null) {
      s = urlMatch.group(1) ?? '';
    } else if (s.contains('://')) {
      return null;
    }

    s = _topicSuffixRegex.hasMatch(s)
        ? s.replaceFirst(_topicSuffixRegex, '').trim()
        : s;
    while (s.startsWith('@')) {
      s = s.substring(1).trim();
    }
    final slashIdx = s.indexOf('/');
    if (slashIdx >= 0) s = s.substring(0, slashIdx);
    final queryIdx = s.indexOf('?');
    if (queryIdx >= 0) s = s.substring(0, queryIdx);
    final fragIdx = s.indexOf('#');
    if (fragIdx >= 0) s = s.substring(0, fragIdx);

    final lower = s.toLowerCase().replaceAll(_handleKeepRegex, '');
    if (_stopWords.contains(lower) || lower.length < minHandleLength) {
      return null;
    }
    final compact = lower.replaceAll(_compactStripRegex, '');
    if (compact.length < minHandleLength || _stopWords.contains(compact)) {
      return null;
    }
    return lower;
  }

  static String? compactHandleKey(String raw) {
    final stripped = stripYoutubeTopicSuffix(raw);
    if (stripped.isEmpty) return null;
    var clean = stripped.toLowerCase();
    while (clean.startsWith('@')) {
      clean = clean.substring(1);
    }
    clean = clean.replaceAll(
      RegExp(r'[^a-z0-9\u4E00-\u9FFF\u3040-\u30FF\uAC00-\uD7AF]'),
      '',
    );
    if (clean.isEmpty || _stopWords.contains(clean)) return null;
    final hasCjk = _cjkRegex.hasMatch(clean);
    final minLen = hasCjk ? minCjkArtistNameLength : minHandleLength;
    if (clean.runes.length < minLen) return null;
    return clean;
  }

  static List<String> extractArtistCandidates(String artist) {
    final stripped = stripYoutubeTopicSuffix(artist);
    if (stripped.isEmpty) return const <String>[];
    final results = <String>{stripped};
    final primary = extractPrimaryArtistDisplay(stripped);
    if (primary.isNotEmpty) results.add(primary);
    for (final part in stripped.split(_splitArtistRegex)) {
      final t = part.trim();
      if (t.isNotEmpty) results.add(t);
    }
    return results.toList(growable: false);
  }
}
