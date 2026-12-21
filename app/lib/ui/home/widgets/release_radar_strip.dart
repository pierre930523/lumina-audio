import 'package:material_ui/material_ui.dart';

import '../../../models/release_radar_models.dart';
import '../../../models/streaming_models.dart';
import '../../../models/studio_models.dart';
import '../../../services/audio_service.dart';
import '../../../services/release_radar_service.dart';
import '../../artwork/album_artwork_view.dart';
import '../../common/frosted_glass_container.dart';
import '../../theme/lumina_glass_theme.dart';
import '../../theme/lumina_tokens.dart';

/// Compact Liquid Glass Release Radar strip embedded in Home layouts.
class ReleaseRadarStrip extends StatelessWidget {
  final ReleaseRadarService service;
  final AudioService audioService;
  final VoidCallback? onOpenAll;
  final void Function(String albumId)? onOpenLocalAlbum;
  final void Function(StreamingAlbum album)? onOpenStreamingAlbum;
  final void Function(String artistName)? onOpenArtist;

  const ReleaseRadarStrip({
    super.key,
    required this.service,
    required this.audioService,
    this.onOpenAll,
    this.onOpenLocalAlbum,
    this.onOpenStreamingAlbum,
    this.onOpenArtist,
  });

  void _handleOpenRelease(ReleaseRadarItem item) {
    if (item.localAlbumId != null &&
        item.localAlbumId!.isNotEmpty &&
        onOpenLocalAlbum != null) {
      onOpenLocalAlbum!(item.localAlbumId!);
      return;
    }
    if (item.streamingAlbumId != null &&
        item.streamingAlbumId!.isNotEmpty &&
        onOpenStreamingAlbum != null) {
      onOpenStreamingAlbum!(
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
    onOpenArtist?.call(item.artist);
  }

  @override
  Widget build(BuildContext context) {
    final glass = LuminaGlassTheme.of(context);
    return ListenableBuilder(
      listenable: service,
      builder: (context, _) {
        final combined = <ReleaseRadarItem>[
          ...service.thisWeekReleases,
          ...service.recentReleases,
        ];
        final preview = combined.take(8).toList(growable: false);
        final weekCount = service.thisWeekReleases.length;

        return Column(
          key: const Key('home_release_radar_strip'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              children: [
                Expanded(
                  child: Row(
                    children: [
                      Text(
                        '發行行事曆',
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: glass.textPrimary,
                          fontSize: 19.0,
                          fontWeight: FontWeight.w600,
                          letterSpacing: -0.25,
                        ),
                      ),
                      if (weekCount > 0) ...[
                        const SizedBox(width: 10),
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 8,
                            vertical: 2,
                          ),
                          decoration: BoxDecoration(
                            color: glass.accent.withValues(alpha: 0.16),
                            borderRadius: BorderRadius.circular(
                              LuminaTokens.radiusPill,
                            ),
                            border: Border.all(
                              color: glass.accent.withValues(alpha: 0.42),
                            ),
                          ),
                          child: Text(
                            '本週 $weekCount',
                            style: TextStyle(
                              color: glass.accent,
                              fontSize: 11,
                              fontWeight: FontWeight.w600,
                            ),
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
                if (onOpenAll != null)
                  MouseRegion(
                    cursor: SystemMouseCursors.click,
                    child: GestureDetector(
                      key: const Key('btn_open_release_radar'),
                      behavior: HitTestBehavior.opaque,
                      onTap: onOpenAll,
                      child: Padding(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 6,
                          vertical: 4,
                        ),
                        child: Text(
                          '全部 >',
                          style: TextStyle(
                            color: glass.textTertiary,
                            fontSize: 12.5,
                            fontWeight: FontWeight.w500,
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
            const SizedBox(height: 14),
            if (preview.isEmpty)
              FrostedGlassContainer(
                blurSigma: glass.glassCardBlur,
                enableBackdropBlur: false,
                color: glass.glassBg,
                borderRadius: BorderRadius.circular(LuminaTokens.radiusMd),
                border: Border.all(color: glass.glassBorder),
                padding: const EdgeInsets.symmetric(
                  horizontal: 16,
                  vertical: 14,
                ),
                child: Row(
                  children: [
                    Icon(
                      Icons.calendar_month_outlined,
                      size: 20,
                      color: glass.textSecondary,
                    ),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Text(
                        service.isLoading
                            ? '正在彙整追蹤與收藏藝人的新發行日期…'
                            : '追蹤或收藏喜愛藝人後，將於此呈現本週與近期新發行專輯與單曲。',
                        style: TextStyle(
                          color: glass.textSecondary,
                          fontSize: 12.5,
                        ),
                      ),
                    ),
                    if (onOpenAll != null)
                      TextButton(
                        onPressed: onOpenAll,
                        child: Text(
                          '開啟行事曆',
                          style: TextStyle(color: glass.accent, fontSize: 12.5),
                        ),
                      ),
                  ],
                ),
              )
            else
              SizedBox(
                height: 104,
                child: ListView.separated(
                  scrollDirection: Axis.horizontal,
                  itemCount: preview.length,
                  separatorBuilder: (_, _) => const SizedBox(width: 12),
                  itemBuilder: (context, index) {
                    final item = preview[index];
                    return SizedBox(
                      width: 268,
                      child: FrostedGlassContainer(
                        key: Key('release_radar_strip_card_${item.id}'),
                        blurSigma: glass.glassCardBlur,
                        enableBackdropBlur: false,
                        color: glass.glassBg,
                        borderRadius: BorderRadius.circular(
                          LuminaTokens.radiusMd,
                        ),
                        border: Border.all(color: glass.glassBorder),
                        child: Material(
                          type: MaterialType.transparency,
                          child: InkWell(
                            borderRadius: BorderRadius.circular(
                              LuminaTokens.radiusMd,
                            ),
                            hoverColor: glass.glassBgHover,
                            onTap: () => _handleOpenRelease(item),
                            child: Padding(
                              padding: const EdgeInsets.all(10),
                              child: Row(
                                children: [
                                  AlbumArtworkView(
                                    album: CanonicalAlbumSummary(
                                      id: item.localAlbumId ?? item.id,
                                      title: item.title,
                                      artist: item.artist,
                                      coverUrl: item.coverUrl,
                                      provider: item.providerKind,
                                    ),
                                    size: 76,
                                    audioService: audioService,
                                    fullResolution: false,
                                    frameless: true,
                                    borderRadius: BorderRadius.circular(8),
                                  ),
                                  const SizedBox(width: 12),
                                  Expanded(
                                    child: Column(
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      mainAxisAlignment:
                                          MainAxisAlignment.center,
                                      children: [
                                        Row(
                                          children: [
                                            Text(
                                              item.kind.label,
                                              style: TextStyle(
                                                color: glass.accent,
                                                fontSize: 10.5,
                                                fontWeight: FontWeight.w700,
                                              ),
                                            ),
                                            const SizedBox(width: 6),
                                            Text(
                                              item.formattedDate,
                                              style: TextStyle(
                                                color: glass.textTertiary,
                                                fontSize: 10.5,
                                              ),
                                            ),
                                          ],
                                        ),
                                        const SizedBox(height: 4),
                                        Text(
                                          item.title,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: TextStyle(
                                            color: glass.textPrimary,
                                            fontSize: 13,
                                            fontWeight: FontWeight.w600,
                                          ),
                                        ),
                                        const SizedBox(height: 2),
                                        Text(
                                          item.artist,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: TextStyle(
                                            color: glass.textSecondary,
                                            fontSize: 11.5,
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        ),
                      ),
                    );
                  },
                ),
              ),
          ],
        );
      },
    );
  }
}
