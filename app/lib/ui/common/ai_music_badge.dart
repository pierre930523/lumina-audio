import 'package:material_ui/material_ui.dart';

import '../../models/ai_music_filter_models.dart';
import '../../models/playback_state.dart';
import '../../services/ai_music_filter_service.dart';
import '../theme/lumina_tokens.dart';

/// Propagates [AiMusicFilterService] down the widget tree without prop-drilling.
class AiMusicFilterScope extends InheritedNotifier<AiMusicFilterService> {
  const AiMusicFilterScope({
    super.key,
    required AiMusicFilterService super.notifier,
    required super.child,
  });

  static AiMusicFilterService? maybeOf(BuildContext context) {
    final scope = context
        .dependOnInheritedWidgetOfExactType<AiMusicFilterScope>();
    return scope?.notifier;
  }
}

/// Subtle pill rendered on track rows when a track or artist matches
/// community AI blocklists and `showAiMusicBadge` is enabled.
class AiSuspectedBadge extends StatelessWidget {
  final TrackInfo? track;
  final String? artist;
  final String? artistId;

  const AiSuspectedBadge.forTrack(TrackInfo this.track, {super.key})
    : artist = null,
      artistId = null;

  const AiSuspectedBadge.forArtist({
    super.key,
    required String this.artist,
    this.artistId,
  }) : track = null;

  @override
  Widget build(BuildContext context) {
    final svc = AiMusicFilterScope.maybeOf(context);
    if (svc == null || !svc.showBadgeEnabled) {
      return const SizedBox.shrink();
    }

    final AiMusicMatch? match = track != null
        ? svc.matchTrack(track!)
        : (artist != null
              ? svc.matchArtist(artist!, artistId: artistId)
              : null);
    if (match == null) {
      return const SizedBox.shrink();
    }

    final badgeKey = Key('ai_suspected_badge_${track?.id ?? artist}');
    return Padding(
      padding: const EdgeInsets.only(left: 6),
      child: Tooltip(
        message: '來源清單命中：${match.sourceLabel}',
        child: Container(
          key: badgeKey,
          padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1.5),
          decoration: BoxDecoration(
            color: LuminaTokens.statusWarning.withValues(alpha: 0.12),
            borderRadius: BorderRadius.circular(LuminaTokens.radiusPill),
            border: Border.all(
              color: LuminaTokens.statusWarning.withValues(alpha: 0.38),
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                Icons.auto_awesome_outlined,
                size: 10.5,
                color: LuminaTokens.statusWarning.withValues(alpha: 0.9),
              ),
              const SizedBox(width: 3),
              const Text(
                '疑似 AI',
                style: TextStyle(
                  color: LuminaTokens.statusWarning,
                  fontSize: 10,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
