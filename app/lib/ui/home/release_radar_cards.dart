part of 'release_radar_view.dart';

class _RadarFilterChip extends StatelessWidget {
  final String label;
  final bool selected;
  final LuminaGlassTheme glass;
  final VoidCallback onTap;

  const _RadarFilterChip({
    super.key,
    required this.label,
    required this.selected,
    required this.glass,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context) {
    return ChoiceChip(
      label: Text(
        label,
        style: TextStyle(
          fontSize: 12,
          color: selected ? glass.textPrimary : glass.textSecondary,
          fontWeight: selected ? FontWeight.w600 : FontWeight.w400,
        ),
      ),
      selected: selected,
      onSelected: (_) => onTap(),
      backgroundColor: glass.pillBg,
      selectedColor: glass.glassBgActive,
      side: BorderSide(
        color: selected ? glass.glassBorderStrong : glass.pillBorder,
      ),
    );
  }
}

class _ReleaseRadarItemCard extends StatelessWidget {
  final ReleaseRadarItem item;
  final LuminaGlassTheme glass;
  final AudioService audioService;
  final LibraryIndexCache? libraryCache;
  final VoidCallback onTap;

  const _ReleaseRadarItemCard({
    required this.item,
    required this.glass,
    required this.audioService,
    this.libraryCache,
    required this.onTap,
  });

  @override
  Widget build(BuildContext context) {
    return FrostedGlassContainer(
      key: Key('release_radar_card_${item.id}'),
      blurSigma: glass.glassCardBlur,
      enableBackdropBlur: false,
      color: glass.glassBg,
      borderRadius: BorderRadius.circular(LuminaTokens.radiusMd),
      border: Border.all(color: glass.glassBorder),
      child: Material(
        type: MaterialType.transparency,
        child: InkWell(
          borderRadius: BorderRadius.circular(LuminaTokens.radiusMd),
          hoverColor: glass.glassBgHover,
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.all(12),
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
                  size: 64,
                  audioService: audioService,
                  libraryCache: libraryCache,
                  fullResolution: false,
                  frameless: true,
                  borderRadius: BorderRadius.circular(8),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Row(
                        children: [
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 1.5,
                            ),
                            decoration: BoxDecoration(
                              color: glass.accent.withValues(alpha: 0.14),
                              borderRadius: BorderRadius.circular(6),
                            ),
                            child: Text(
                              item.kind.label,
                              style: TextStyle(
                                color: glass.accent,
                                fontSize: 10.5,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          ),
                          const SizedBox(width: 6),
                          Text(
                            item.formattedDate,
                            style: TextStyle(
                              color: glass.textSecondary,
                              fontSize: 11,
                            ),
                          ),
                          const Spacer(),
                          Text(
                            item.providerLabel,
                            style: TextStyle(
                              color: glass.textTertiary,
                              fontSize: 10.5,
                            ),
                          ),
                        ],
                      ),
                      const SizedBox(height: 6),
                      Text(
                        item.title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: glass.textPrimary,
                          fontSize: 13.5,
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
                          fontSize: 12,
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
    );
  }
}
