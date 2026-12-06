import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:material_ui/material_ui.dart';

import '../../../models/audio_format.dart';
import '../../../models/playback_state.dart';
import '../../../models/studio_models.dart';
import '../../../services/audio_service.dart';
import '../../../services/home_dashboard_data_controller.dart';
import '../../../services/library_index_cache.dart';
import '../../artwork/album_artwork_view.dart';
import '../../common/track_context_menu.dart';
import '../../common/track_hover_prefetch.dart';
import '../../theme/lumina_glass_theme.dart';
import '../../theme/smooth_scroll.dart';

part 'minimal_album_card_actions.dart';

/// Frameless `1:1` square album card with GPU-composited hover lift/play fade
/// and optional [minimalCoverMode] overlay.
class MinimalAlbumCard extends StatefulWidget {
  final HomeMediaCardItem item;
  final AudioService audioService;
  final LibraryIndexCache? libraryCache;
  final bool minimalCoverMode;
  final double borderRadius;
  final VoidCallback? onTap;
  final VoidCallback? onPlay;
  final void Function(String albumId)? onOpenAlbumDetail;
  final void Function(String playlistId)? onOpenSmartPlaylist;
  final VoidCallback? onOpenAlbums;
  final Map<String, SmartPlaylistEvaluation> smartPlaylistEvals;

  const MinimalAlbumCard({
    super.key,
    required this.item,
    required this.audioService,
    this.libraryCache,
    this.minimalCoverMode = false,
    this.borderRadius = 12.0,
    this.onTap,
    this.onPlay,
    this.onOpenAlbumDetail,
    this.onOpenSmartPlaylist,
    this.onOpenAlbums,
    this.smartPlaylistEvals = const {},
  });

  @override
  State<MinimalAlbumCard> createState() => _MinimalAlbumCardState();
}

class _MinimalAlbumCardState extends State<MinimalAlbumCard>
    with SingleTickerProviderStateMixin {
  static const Duration _hoverDuration = Duration(milliseconds: 180);
  static const Curve _hoverCurve = Curves.easeOutCubic;

  late final AnimationController _overlayController;
  late final CurvedAnimation _overlayOpacity;

  bool _hovered = false;
  bool _focused = false;
  bool _overlayMounted = false;
  bool get _showOverlay => _hovered || _focused;

  @override
  void initState() {
    super.initState();
    _overlayController = AnimationController(
      vsync: this,
      duration: _hoverDuration,
    )..addStatusListener(_handleOverlayStatusChanged);
    _overlayOpacity = CurvedAnimation(
      parent: _overlayController,
      curve: _hoverCurve,
      reverseCurve: _hoverCurve.flipped,
    );
  }

  @override
  void dispose() {
    _overlayController.removeStatusListener(_handleOverlayStatusChanged);
    _overlayOpacity.dispose();
    _overlayController.dispose();
    super.dispose();
  }

  void _handleOverlayStatusChanged(AnimationStatus status) {
    if (status == AnimationStatus.dismissed &&
        !_showOverlay &&
        _overlayMounted) {
      if (!mounted) return;
      setState(() => _overlayMounted = false);
    }
  }

  void _updateOverlayVisibility({bool? hovered, bool? focused}) {
    final nextHovered = hovered ?? _hovered;
    final nextFocused = focused ?? _focused;
    if (nextHovered == _hovered && nextFocused == _focused) return;
    final nextShow = nextHovered || nextFocused;
    setState(() {
      _hovered = nextHovered;
      _focused = nextFocused;
      if (nextShow) _overlayMounted = true;
    });
    if (nextShow) {
      _overlayController.forward();
    } else {
      _overlayController.reverse();
    }
  }

  void _handleTap() {
    if (widget.onTap != null) {
      widget.onTap!();
      return;
    }
    openHomeMediaItem(
      context: context,
      audioService: widget.audioService,
      item: widget.item,
      onOpenAlbumDetail: widget.onOpenAlbumDetail,
      onOpenSmartPlaylist: widget.onOpenSmartPlaylist,
      onOpenAlbums: widget.onOpenAlbums,
    );
  }

  void _handlePlay() {
    if (widget.onPlay != null) {
      widget.onPlay!();
      return;
    }
    unawaited(
      playHomeMediaItem(
        context: context,
        audioService: widget.audioService,
        item: widget.item,
        libraryCache: widget.libraryCache,
        smartPlaylistEvals: widget.smartPlaylistEvals,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final glass = LuminaGlassTheme.of(context);
    final radius = BorderRadius.circular(widget.borderRadius);
    final item = widget.item;
    final track = item.track;

    return TrackHoverPrefetch(
      track: track,
      enabled: track != null,
      child: RepaintBoundary(
        child: ScrollCardEntrance(
          child: FocusableActionDetector(
            mouseCursor: SystemMouseCursors.click,
            onShowHoverHighlight: (h) => _updateOverlayVisibility(hovered: h),
            onShowFocusHighlight: (f) => _updateOverlayVisibility(focused: f),
            actions: <Type, Action<Intent>>{
              ActivateIntent: CallbackAction<ActivateIntent>(
                onInvoke: (_) {
                  _handleTap();
                  return null;
                },
              ),
            },
            child: Semantics(
              button: true,
              label: '${item.title} ${item.subtitle}',
              child: GestureDetector(
                behavior: HitTestBehavior.opaque,
                onTap: _handleTap,
                onSecondaryTapUp: track == null
                    ? null
                    : (d) => showTrackContextMenu(
                          context: context,
                          audioService: widget.audioService,
                          track: track,
                          globalPosition: d.globalPosition,
                          libraryCache: widget.libraryCache,
                        ),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    _buildArtworkTile(glass, radius, item),
                    if (!widget.minimalCoverMode) ...[
                      const SizedBox(height: 10),
                      Text(
                        item.title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          color: glass.textPrimary,
                          fontSize: 13.5,
                          fontWeight: FontWeight.w600,
                          letterSpacing: -0.1,
                          height: 1.25,
                        ),
                      ),
                      const SizedBox(height: 2),
                      Text(
                        item.subtitle,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(color: glass.textSecondary, fontSize: 12.0, height: 1.25),
                      ),
                    ],
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildArtworkTile(LuminaGlassTheme glass, BorderRadius radius, HomeMediaCardItem item) {
    return AnimatedScale(
      scale: _hovered ? 1.02 : 1.0,
      duration: _hoverDuration,
      curve: _hoverCurve,
      child: AspectRatio(
        aspectRatio: 1,
        child: LayoutBuilder(
          builder: (context, constraints) {
            final side = math.max(
              48.0,
              constraints.maxWidth.isFinite ? constraints.maxWidth : 180.0,
            );
            return DecoratedBox(
              decoration: BoxDecoration(borderRadius: radius, boxShadow: glass.coverShadow),
              child: Stack(
                fit: StackFit.expand,
                clipBehavior: Clip.none,
                children: [
                  if (_overlayMounted)
                    Positioned.fill(
                      child: IgnorePointer(
                        child: FadeTransition(
                          opacity: _overlayOpacity,
                          child: DecoratedBox(
                            decoration: BoxDecoration(
                              borderRadius: radius,
                              boxShadow: glass.coverHoverShadow,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ClipRRect(
                    borderRadius: radius,
                    child: Stack(
                      fit: StackFit.expand,
                      children: [
                        AlbumArtworkView(
                          track: item.track,
                          album: item.album,
                          size: side,
                          audioService: widget.audioService,
                          libraryCache: widget.libraryCache,
                          fullResolution: false,
                          frameless: true,
                          borderRadius: radius,
                          boxShadow: const [],
                        ),
                        Positioned.fill(
                          child: IgnorePointer(
                            child: DecoratedBox(
                              decoration: BoxDecoration(
                                borderRadius: radius,
                                border: Border.all(
                                  color: Colors.white.withValues(
                                    alpha: glass.isDark ? 0.08 : 0.65,
                                  ),
                                  width: 0.5,
                                ),
                              ),
                            ),
                          ),
                        ),
                        if (widget.minimalCoverMode && _overlayMounted)
                          _buildHoverOverlay(radius, item),
                        if (_overlayMounted)
                          Positioned(
                            right: 10,
                            bottom: 10,
                            child: _buildPlayButton(glass, item),
                          ),
                      ],
                    ),
                  ),
                ],
              ),
            );
          },
        ),
      ),
    );
  }

  Widget _buildHoverOverlay(BorderRadius radius, HomeMediaCardItem item) {
    return IgnorePointer(
      child: FadeTransition(
        opacity: _overlayOpacity,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: radius,
            gradient: const LinearGradient(
              begin: Alignment.topCenter,
              end: Alignment.bottomCenter,
              stops: [0.35, 1.0],
              colors: [Colors.transparent, Color(0xD90A0C12)],
            ),
          ),
          child: Align(
            alignment: Alignment.bottomLeft,
            child: Padding(
              padding: const EdgeInsets.fromLTRB(12, 0, 54, 12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    item.title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xF5FFFFFF),
                      fontSize: 13.0,
                      fontWeight: FontWeight.w600,
                      height: 1.25,
                    ),
                  ),
                  const SizedBox(height: 2),
                  Text(
                    item.subtitle,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xCCFFFFFF),
                      fontSize: 11.5,
                      height: 1.25,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildPlayButton(LuminaGlassTheme glass, HomeMediaCardItem item) {
    final pillBg = glass.isDark ? const Color(0xBD14161B) : const Color(0xDCFFFFFF);
    return FadeTransition(
      opacity: _overlayOpacity,
      child: Tooltip(
        message: '播放 ${item.title}',
        child: Semantics(
          button: true,
          label: '播放 ${item.title}',
          child: GestureDetector(
            key: Key('minimal_card_play_${item.id}'),
            behavior: HitTestBehavior.opaque,
            onTap: _handlePlay,
            child: ClipOval(
              child: BackdropFilter(
                filter: ui.ImageFilter.blur(sigmaX: 12, sigmaY: 12),
                child: Container(
                  width: 36,
                  height: 36,
                  decoration: BoxDecoration(
                    shape: BoxShape.circle,
                    color: pillBg,
                    border: Border.all(color: glass.glassBorderStrong),
                  ),
                  child: Icon(Icons.play_arrow_rounded, size: 20, color: glass.textPrimary),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
