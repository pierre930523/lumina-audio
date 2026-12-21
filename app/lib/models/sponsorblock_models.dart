enum SponsorBlockCategory {
  musicOfftopic(
    'music_offtopic',
    '非音樂片段 (片頭／片尾／間奏)',
    '跳過 MV 片頭動畫、片尾字幕或長段對話',
    '已自動跳過非音樂片段',
  ),
  sponsor(
    'sponsor',
    '置入廣告／贊助工商',
    '跳過影片內的付費推廣與贊助口播',
    '已自動跳過贊助片段',
  ),
  selfpromo(
    'selfpromo',
    '自我推廣／頻道宣傳',
    '跳過訂閱提醒、周邊商品或活動宣傳',
    '已自動跳過自我推廣片段',
  ),
  intro(
    'intro',
    '片頭預告 (Intro)',
    '跳過重複出現的片頭過場片段',
    '已自動跳過片頭片段',
  ),
  outro(
    'outro',
    '片尾名單 (Outro)',
    '跳過片尾演職人員名單與推薦畫面',
    '已自動跳過片尾片段',
  ),
  interaction(
    'interaction',
    '互動提醒 (按讚／訂閱)',
    '跳過口頭呼籲按讚、訂閱或留言的段落',
    '已自動跳過互動提醒片段',
  );

  final String id;
  final String label;
  final String description;
  final String toastText;

  const SponsorBlockCategory(
    this.id,
    this.label,
    this.description,
    this.toastText,
  );

  static const Set<SponsorBlockCategory> defaultCategories =
      <SponsorBlockCategory>{
        SponsorBlockCategory.musicOfftopic,
        SponsorBlockCategory.sponsor,
        SponsorBlockCategory.selfpromo,
      };

  static SponsorBlockCategory? tryFromId(String? raw) {
    final norm = (raw ?? '').trim().toLowerCase();
    for (final cat in SponsorBlockCategory.values) {
      if (cat.id == norm) return cat;
    }
    return null;
  }
}

class SkipSegment {
  final int startMs;
  final int endMs;
  final SponsorBlockCategory category;
  final List<SponsorBlockCategory> categories;

  const SkipSegment({
    required this.startMs,
    required this.endMs,
    required this.category,
    this.categories = const <SponsorBlockCategory>[],
  });

  factory SkipSegment.fromJson(Map<String, dynamic> json) {
    final primary =
        SponsorBlockCategory.tryFromId(json['category']?.toString()) ??
        SponsorBlockCategory.musicOfftopic;
    final rawCats = json['categories'];
    final parsedCats = rawCats is List
        ? rawCats
              .map((e) => SponsorBlockCategory.tryFromId(e?.toString()))
              .whereType<SponsorBlockCategory>()
              .toList(growable: false)
        : <SponsorBlockCategory>[primary];
    return SkipSegment(
      startMs: (json['start_ms'] as num?)?.toInt() ?? 0,
      endMs: (json['end_ms'] as num?)?.toInt() ?? 0,
      category: primary,
      categories: parsedCats.isNotEmpty ? parsedCats : <SponsorBlockCategory>[primary],
    );
  }

  String get key => '${startMs}_$endMs';
  String get toastMessage => category.toastText;

  bool containsPositionMs(int positionMs, {int edgeMarginMs = 250}) {
    if (endMs <= startMs) return false;
    final effectiveEnd = endMs - edgeMarginMs;
    if (effectiveEnd <= startMs) return false;
    return positionMs >= startMs && positionMs < effectiveEnd;
  }
}
