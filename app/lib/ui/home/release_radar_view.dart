import 'package:material_ui/material_ui.dart';

import '../../models/release_radar_models.dart';
import '../../models/streaming_models.dart';
import '../../models/studio_models.dart';
import '../../services/audio_service.dart';
import '../../services/library_index_cache.dart';
import '../../services/release_radar_service.dart';
import '../artwork/album_artwork_view.dart';
import '../common/frosted_glass_container.dart';
import '../theme/lumina_glass_theme.dart';
import '../theme/lumina_tokens.dart';
import '../theme/smooth_scroll.dart';

part 'release_radar_cards.dart';

/// Dedicated Liquid Glass Release Radar calendar page presenting new albums,
/// EPs, and singles grouped into `本週發行` and `近期發行` sorted newest-first.
class ReleaseRadarView extends StatefulWidget {
  final ReleaseRadarService service;
  final AudioService audioService;
  final LibraryIndexCache? libraryCache;
  final void Function(String albumId)? onOpenLocalAlbum;
  final void Function(StreamingAlbum album)? onOpenStreamingAlbum;
  final void Function(String artistName)? onOpenArtist;

  const ReleaseRadarView({
    super.key,
    required this.service,
    required this.audioService,
    this.libraryCache,
    this.onOpenLocalAlbum,
    this.onOpenStreamingAlbum,
    this.onOpenArtist,
  });

  @override
  State<ReleaseRadarView> createState() => _ReleaseRadarViewState();
}

class _ReleaseRadarViewState extends State<ReleaseRadarView> {
  final GlideScrollController _scrollController = GlideScrollController();
  ReleaseKind? _kindFilter;
  ReleaseTimeBucket? _bucketFilter;

  @override
  void dispose() {
    _scrollController.dispose();
    super.dispose();
  }

  List<ReleaseRadarItem> _applyKind(List<ReleaseRadarItem> source) {
    if (_kindFilter == null) return source;
    return source
        .where((item) => item.kind == _kindFilter)
        .toList(growable: false);
  }

  void _openItem(ReleaseRadarItem item) {
    if (item.localAlbumId != null &&
        item.localAlbumId!.isNotEmpty &&
        widget.onOpenLocalAlbum != null) {
      widget.onOpenLocalAlbum!(item.localAlbumId!);
      return;
    }
    if (item.streamingAlbumId != null &&
        item.streamingAlbumId!.isNotEmpty &&
        widget.onOpenStreamingAlbum != null) {
      widget.onOpenStreamingAlbum!(
        StreamingAlbum(
          id: item.streamingAlbumId!,
          title: item.title,
          artist: item.artist,
          year: item.releaseDate.year,
          coverUrl: item.coverUrl,
          providerKind: item.providerKind,
          trackCount: item.trackCount,
        ),
      );
      return;
    }
    widget.onOpenArtist?.call(item.artist);
  }

  @override
  Widget build(BuildContext context) {
    final glass = LuminaGlassTheme.of(context);
    return ListenableBuilder(
      listenable: widget.service,
      builder: (context, _) {
        final thisWeek = _applyKind(widget.service.thisWeekReleases);
        final recent = _applyKind(widget.service.recentReleases);
        final showWeek =
            _bucketFilter == null ||
            _bucketFilter == ReleaseTimeBucket.thisWeek;
        final showRecent =
            _bucketFilter == null || _bucketFilter == ReleaseTimeBucket.recent;
        final totalShown =
            (showWeek ? thisWeek.length : 0) +
            (showRecent ? recent.length : 0);

        return SmoothScrollWrapper(
          controller: _scrollController,
          child: SingleChildScrollView(
            key: const Key('release_radar_view'),
            controller: _scrollController,
            padding: const EdgeInsets.fromLTRB(
              18,
              12,
              18,
              LuminaTokens.bottomScrollClearance,
            ),
            child: Center(
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 1480),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [
                    _buildHeaderCard(glass, thisWeek.length, recent.length),
                    const SizedBox(height: 18),
                    if (totalShown == 0)
                      _buildEmptyCard(glass)
                    else ...[
                      if (showWeek && thisWeek.isNotEmpty) ...[
                        _buildBucketSection(
                          glass: glass,
                          sectionKey: const Key(
                            'release_radar_section_this_week',
                          ),
                          title: '本週發行',
                          subtitle: '最近 7 天內關注與收藏藝人新推出之作品',
                          items: thisWeek,
                        ),
                        const SizedBox(height: 24),
                      ],
                      if (showRecent && recent.isNotEmpty)
                        _buildBucketSection(
                          glass: glass,
                          sectionKey: const Key(
                            'release_radar_section_recent',
                          ),
                          title: '近期發行',
                          subtitle: '近三個月依發行日期倒序排列',
                          items: recent,
                        ),
                    ],
                  ],
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  Widget _buildHeaderCard(
    LuminaGlassTheme glass,
    int weekCount,
    int recentCount,
  ) {
    final loading = widget.service.isLoading;
    final trackedCount = widget.service.trackedArtistNames.length;

    return FrostedGlassContainer(
      blurSigma: glass.glassCardBlur,
      enableBackdropBlur: false,
      color: glass.glassBg,
      borderRadius: BorderRadius.circular(LuminaTokens.glassCardRadius),
      border: Border.all(color: glass.glassBorder),
      padding: const EdgeInsets.all(18),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Container(
                width: 40,
                height: 40,
                decoration: BoxDecoration(
                  color: glass.accent.withValues(alpha: 0.16),
                  borderRadius: BorderRadius.circular(10),
                  border: Border.all(
                    color: glass.accent.withValues(alpha: 0.45),
                  ),
                ),
                child: Icon(
                  Icons.calendar_month_rounded,
                  color: glass.accent,
                  size: 21,
                ),
              ),
              const SizedBox(width: 14),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      '關注藝人新發行行事曆 (Release Radar)',
                      style: TextStyle(
                        color: glass.textPrimary,
                        fontSize: 18,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 3),
                    Text(
                      '已彙整 $trackedCount 位曲庫與收藏藝人・本週 $weekCount 筆・近期 $recentCount 筆',
                      style: TextStyle(
                        color: glass.textSecondary,
                        fontSize: 12.5,
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 12),
              OutlinedButton.icon(
                key: const Key('btn_release_radar_refresh'),
                onPressed: loading
                    ? null
                    : () => widget.service.refresh(forceRemote: true),
                icon: loading
                    ? const SizedBox(
                        width: 14,
                        height: 14,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Icon(Icons.refresh_rounded, size: 16),
                label: Text(loading ? '掃描中…' : '重新掃描發行'),
              ),
            ],
          ),
          const SizedBox(height: 14),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              _RadarFilterChip(
                key: const Key('chip_radar_bucket_all'),
                label: '全部時間',
                selected: _bucketFilter == null,
                glass: glass,
                onTap: () => setState(() => _bucketFilter = null),
              ),
              for (final bucket in ReleaseTimeBucket.values)
                _RadarFilterChip(
                  key: Key('chip_radar_bucket_${bucket.name}'),
                  label: bucket.label,
                  selected: _bucketFilter == bucket,
                  glass: glass,
                  onTap: () => setState(() => _bucketFilter = bucket),
                ),
              const SizedBox(width: 8),
              _RadarFilterChip(
                key: const Key('chip_radar_kind_all'),
                label: '全部格式',
                selected: _kindFilter == null,
                glass: glass,
                onTap: () => setState(() => _kindFilter = null),
              ),
              for (final kind in ReleaseKind.values)
                _RadarFilterChip(
                  key: Key('chip_radar_kind_${kind.id}'),
                  label: kind.label,
                  selected: _kindFilter == kind,
                  glass: glass,
                  onTap: () => setState(() => _kindFilter = kind),
                ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildEmptyCard(LuminaGlassTheme glass) {
    return FrostedGlassContainer(
      blurSigma: glass.glassCardBlur,
      enableBackdropBlur: false,
      color: glass.glassBg,
      borderRadius: BorderRadius.circular(LuminaTokens.glassCardRadius),
      border: Border.all(color: glass.glassBorder),
      padding: const EdgeInsets.symmetric(horizontal: 24, vertical: 36),
      child: Column(
        children: [
          Icon(
            Icons.new_releases_outlined,
            size: 38,
            color: glass.textTertiary,
          ),
          const SizedBox(height: 10),
          Text(
            '目前篩選條件下沒有符合的近期發行項目',
            style: TextStyle(
              color: glass.textPrimary,
              fontSize: 14,
              fontWeight: FontWeight.w600,
            ),
          ),
          const SizedBox(height: 4),
          Text(
            '嘗試切換篩選分類，或點擊上方「重新掃描發行」抓取最新公開發行紀錄。',
            style: TextStyle(color: glass.textSecondary, fontSize: 12.5),
          ),
        ],
      ),
    );
  }

  Widget _buildBucketSection({
    required LuminaGlassTheme glass,
    required Key sectionKey,
    required String title,
    required String subtitle,
    required List<ReleaseRadarItem> items,
  }) {
    return Column(
      key: sectionKey,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(
          title,
          style: TextStyle(
            color: glass.textPrimary,
            fontSize: 17,
            fontWeight: FontWeight.w700,
          ),
        ),
        const SizedBox(height: 2),
        Text(
          subtitle,
          style: TextStyle(color: glass.textSecondary, fontSize: 12),
        ),
        const SizedBox(height: 12),
        LayoutBuilder(
          builder: (context, constraints) {
            final maxW = constraints.maxWidth;
            final cols = maxW >= 1100 ? 3 : (maxW >= 680 ? 2 : 1);
            const gap = 12.0;
            final cardW = (maxW - gap * (cols - 1)) / cols;
            return Wrap(
              spacing: gap,
              runSpacing: gap,
              children: [
                for (final item in items)
                  SizedBox(
                    width: cardW,
                    child: _ReleaseRadarItemCard(
                      item: item,
                      glass: glass,
                      audioService: widget.audioService,
                      libraryCache: widget.libraryCache,
                      onTap: () => _openItem(item),
                    ),
                  ),
              ],
            );
          },
        ),
      ],
    );
  }
}
