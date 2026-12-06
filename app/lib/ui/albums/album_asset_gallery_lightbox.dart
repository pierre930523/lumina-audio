import 'dart:async';
import 'dart:collection';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../../main.dart';
import '../../models/studio_models.dart';
import '../../services/audio_service.dart';
import '../common/frosted_glass_container.dart';
import '../theme/lumina_tokens.dart';

part 'album_asset_gallery_helpers.dart';

/// Fullscreen Frosted Glass multi-image gallery lightbox with lazy loading,
/// pan/zoom (`InteractiveViewer`), keyboard navigation, and thumbnail strip.
class AlbumAssetGalleryLightbox extends StatefulWidget {
  final AudioService audioService;
  final List<AlbumAssetRecord> images;
  final int initialIndex;

  const AlbumAssetGalleryLightbox({
    super.key,
    required this.audioService,
    required this.images,
    this.initialIndex = 0,
  });

  static Future<void> show(
    BuildContext context, {
    required AudioService audioService,
    required List<AlbumAssetRecord> images,
    int initialIndex = 0,
  }) {
    if (images.isEmpty) return Future<void>.value();
    return showGeneralDialog<void>(
      context: context,
      barrierDismissible: true,
      barrierLabel: '關閉圖片檢視器',
      barrierColor: LuminaTokens.scrimBg,
      transitionDuration: const Duration(milliseconds: 180),
      pageBuilder: (ctx, _, _) => AlbumAssetGalleryLightbox(
        key: const Key('album_asset_gallery_lightbox'),
        audioService: audioService,
        images: images,
        initialIndex: initialIndex.clamp(0, images.length - 1),
      ),
      transitionBuilder: (_, anim, _, child) => FadeTransition(
        opacity: CurvedAnimation(parent: anim, curve: LuminaTokens.motionCurve),
        child: child,
      ),
    );
  }

  @override
  State<AlbumAssetGalleryLightbox> createState() =>
      _AlbumAssetGalleryLightboxState();
}

class _AlbumAssetGalleryLightboxState extends State<AlbumAssetGalleryLightbox> {
  static const double _thumbnailSize = 56;
  static const int _preloadRadius = 2;
  static const int _maxByteCacheEntries = 7;

  final TransformationController _transformCtrl = TransformationController();
  final FocusNode _focusNode = FocusNode(debugLabel: 'album_gallery_lightbox');
  final _LightboxByteLruCache _byteCache = _LightboxByteLruCache(
    maxEntries: _maxByteCacheEntries,
  );
  final Set<String> _loadingIds = <String>{};
  int? _lastThumbCacheWidth;
  late int _index;

  @override
  void initState() {
    super.initState();
    _index = widget.initialIndex.clamp(0, widget.images.length - 1);
    _preloadAround(_index);
  }

  @override
  void dispose() {
    _byteCache.clear(onEvict: _evictDecodedImages);
    _loadingIds.clear();
    _transformCtrl.dispose();
    _focusNode.dispose();
    super.dispose();
  }

  List<String> _activeWindowIds(int centerIndex) {
    final len = widget.images.length;
    if (len == 0) return const <String>[];
    final ids = <String>[];
    final seen = <String>{};
    void addAt(int rawIndex) {
      final wrapped = ((rawIndex % len) + len) % len;
      final id = widget.images[wrapped].id;
      if (seen.add(id)) {
        ids.add(id);
      }
    }

    addAt(centerIndex);
    for (var offset = 1; offset <= _preloadRadius; offset++) {
      addAt(centerIndex + offset);
      addAt(centerIndex - offset);
    }
    return ids;
  }

  bool _isInActiveWindow(String assetId) =>
      _activeWindowIds(_index).contains(assetId);

  void _preloadAround(int centerIndex) {
    if (widget.images.isEmpty) return;
    final windowIds = _activeWindowIds(centerIndex);
    for (final id in windowIds.reversed) {
      _byteCache.touch(id);
    }
    for (final id in windowIds) {
      _ensureLoaded(id);
    }
  }

  void _evictDecodedImages(Uint8List? bytes) {
    if (bytes == null || bytes.isEmpty) return;
    final fullProvider = MemoryImage(bytes);
    unawaited(fullProvider.evict());
    final thumbWidth = _lastThumbCacheWidth;
    if (thumbWidth != null) {
      unawaited(ResizeImage(fullProvider, width: thumbWidth).evict());
    }
  }

  Future<void> _ensureLoaded(String assetId) async {
    if (_byteCache.containsKey(assetId) || _loadingIds.contains(assetId)) {
      return;
    }
    _loadingIds.add(assetId);
    try {
      final bytes = await widget.audioService.readAlbumAssetBytes(assetId);
      _loadingIds.remove(assetId);
      if (!mounted || !_isInActiveWindow(assetId)) return;
      setState(() {
        _byteCache.put(
          assetId,
          bytes,
          protectedKey: widget.images[_index].id,
          onEvict: _evictDecodedImages,
        );
      });
    } catch (_) {
      _loadingIds.remove(assetId);
      if (!mounted || !_isInActiveWindow(assetId)) return;
      setState(() {
        _byteCache.put(
          assetId,
          null,
          protectedKey: widget.images[_index].id,
          onEvict: _evictDecodedImages,
        );
      });
    }
  }

  void _selectIndex(int next) {
    if (widget.images.isEmpty) return;
    final clamped = next.clamp(0, widget.images.length - 1);
    if (clamped == _index) return;
    _resetZoom();
    setState(() => _index = clamped);
    _preloadAround(clamped);
  }

  void _step(int delta) {
    if (widget.images.length <= 1) return;
    final next = (_index + delta) % widget.images.length;
    _selectIndex(next < 0 ? next + widget.images.length : next);
  }

  void _zoomBy(double factor) {
    final current = _transformCtrl.value.getMaxScaleOnAxis();
    final target = (current * factor).clamp(0.5, 5.0);
    _transformCtrl.value = Matrix4.diagonal3Values(target, target, 1.0);
  }

  void _resetZoom() {
    _transformCtrl.value = Matrix4.identity();
  }

  KeyEventResult _handleKeyEvent(FocusNode _, KeyEvent event) {
    if (event is! KeyDownEvent && event is! KeyRepeatEvent) {
      return KeyEventResult.ignored;
    }
    final key = event.logicalKey;
    if (key == LogicalKeyboardKey.arrowRight) {
      _step(1);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.arrowLeft) {
      _step(-1);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.escape) {
      Navigator.of(context).pop();
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.equal ||
        key == LogicalKeyboardKey.add ||
        key == LogicalKeyboardKey.numpadAdd) {
      _zoomBy(1.25);
      return KeyEventResult.handled;
    }
    if (key == LogicalKeyboardKey.minus ||
        key == LogicalKeyboardKey.numpadSubtract) {
      _zoomBy(0.8);
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  @override
  Widget build(BuildContext context) {
    final asset = widget.images[_index];
    final bytes = _byteCache[asset.id];
    final isLoading = !_byteCache.containsKey(asset.id);
    final resLabel = (asset.width != null &&
            asset.height != null &&
            asset.width! > 0 &&
            asset.height! > 0)
        ? '${asset.width} × ${asset.height}'
        : null;
    final sizeLabel = formatAlbumAssetFileSize(asset.fileSize);

    return Focus(
      focusNode: _focusNode,
      autofocus: true,
      onKeyEvent: _handleKeyEvent,
      child: Material(
        type: MaterialType.transparency,
        child: SafeArea(
          child: Padding(
            padding: const EdgeInsets.all(LuminaTokens.spaceMd),
            child: Column(
              children: [
                _buildTopBar(asset, resLabel, sizeLabel),
                const SizedBox(height: LuminaTokens.spaceSm),
                Expanded(
                  child: Stack(
                    alignment: Alignment.center,
                    children: [
                      Positioned.fill(
                        child: _buildViewport(asset, bytes, isLoading),
                      ),
                      if (widget.images.length > 1) ...[
                        Positioned(
                          left: 12,
                          child: _NavCircleButton(
                            buttonKey: const Key('btn_lightbox_prev'),
                            icon: Icons.chevron_left_rounded,
                            tooltip: '上一張 (←)',
                            onPressed: () => _step(-1),
                          ),
                        ),
                        Positioned(
                          right: 12,
                          child: _NavCircleButton(
                            buttonKey: const Key('btn_lightbox_next'),
                            icon: Icons.chevron_right_rounded,
                            tooltip: '下一張 (→)',
                            onPressed: () => _step(1),
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
                if (widget.images.length > 1) ...[
                  const SizedBox(height: LuminaTokens.spaceSm),
                  _buildThumbnailStrip(),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildViewport(
    AlbumAssetRecord asset,
    Uint8List? bytes,
    bool isLoading,
  ) {
    if (isLoading) {
      return const Center(
        child: CircularProgressIndicator(
          strokeWidth: 2,
          color: LuminaTokens.glassTextPrimary,
        ),
      );
    }
    if (bytes == null || bytes.isEmpty) {
      return const Center(
        child: Text(
          '無法載入此圖片',
          style: TextStyle(color: LuminaTokens.textSecondary, fontSize: 13),
        ),
      );
    }
    return ClipRRect(
      borderRadius: BorderRadius.circular(LuminaTokens.radiusMd),
      child: InteractiveViewer(
        key: Key('lightbox_interactive_viewer_${asset.id}'),
        transformationController: _transformCtrl,
        minScale: 0.5,
        maxScale: 5.0,
        child: Center(
          child: Image.memory(
            bytes,
            fit: BoxFit.contain,
            gaplessPlayback: true,
            errorBuilder: (_, _, _) => const Text(
              '圖片格式無效',
              style: TextStyle(color: LuminaTokens.textSecondary),
            ),
          ),
        ),
      ),
    );
  }

  Widget _buildThumbnailStrip() {
    final dpr = MediaQuery.maybeDevicePixelRatioOf(context) ?? 1.0;
    final effectiveScale = UiScaleScope.isAppliedToMediaQuery(context)
        ? 1.0
        : UiScaleScope.maybeOf(context);
    final thumbCacheWidth = (_thumbnailSize * dpr * effectiveScale)
        .ceil()
        .clamp(56, 256);
    _lastThumbCacheWidth = thumbCacheWidth;

    return FrostedGlassContainer(
      key: const Key('lightbox_thumbnail_strip'),
      blurSigma: LuminaTokens.glassPillBlur,
      color: LuminaTokens.glassDialogBg,
      borderRadius: BorderRadius.circular(LuminaTokens.radiusMd),
      border: Border.all(color: LuminaTokens.glassCardBorder),
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      child: SizedBox(
        height: _thumbnailSize,
        child: ListView.separated(
          scrollDirection: Axis.horizontal,
          shrinkWrap: true,
          itemCount: widget.images.length,
          separatorBuilder: (_, _) => const SizedBox(width: 8),
          itemBuilder: (_, i) {
            final item = widget.images[i];
            final thumbBytes = _byteCache[item.id];
            final selected = i == _index;
            return GestureDetector(
              key: Key('lightbox_thumb_$i'),
              onTap: () => _selectIndex(i),
              child: MouseRegion(
                cursor: SystemMouseCursors.click,
                child: AnimatedContainer(
                  duration: LuminaTokens.hoverDuration,
                  width: _thumbnailSize,
                  height: _thumbnailSize,
                  decoration: BoxDecoration(
                    color: LuminaTokens.glassPillBg,
                    borderRadius: BorderRadius.circular(LuminaTokens.radiusSm),
                    border: Border.all(
                      color: selected
                          ? LuminaTokens.accentBlue
                          : LuminaTokens.glassPillBorder,
                      width: selected ? 2 : 1,
                    ),
                  ),
                  clipBehavior: Clip.antiAlias,
                  child: thumbBytes != null && thumbBytes.isNotEmpty
                      ? Image.memory(
                          thumbBytes,
                          fit: BoxFit.cover,
                          cacheWidth: thumbCacheWidth,
                          gaplessPlayback: true,
                        )
                      : const Icon(
                          Icons.image_outlined,
                          size: 18,
                          color: LuminaTokens.textMuted,
                        ),
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}
