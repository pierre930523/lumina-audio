part of 'minimal_album_card.dart';

/// Plays a [HomeMediaCardItem] immediately via smart playlist, track, or album.
Future<void> playHomeMediaItem({
  required BuildContext context,
  required AudioService audioService,
  required HomeMediaCardItem item,
  LibraryIndexCache? libraryCache,
  Map<String, SmartPlaylistEvaluation> smartPlaylistEvals = const {},
}) async {
  final messenger = ScaffoldMessenger.maybeOf(context);
  final pid = item.smartPlaylistId;
  if (pid != null && pid.isNotEmpty) {
    final ev =
        smartPlaylistEvals[pid] ?? await audioService.evaluateSmartPlaylist(pid);
    final playable = (ev?.tracks ?? const <TrackInfo>[])
        .where((t) => t.preference != -1)
        .toList();
    if (playable.isNotEmpty) {
      await audioService.playQueue(playable, excludeBanned: true);
      return;
    }
  }
  if (item.track != null) {
    await audioService.play(track: item.track);
    return;
  }
  final album = item.album;
  if (album != null) {
    await _playCanonicalAlbum(
      messenger: messenger,
      audioService: audioService,
      album: album,
      libraryCache: libraryCache,
    );
  }
}

/// Opens detail view for a [HomeMediaCardItem] (or plays directly if no album).
void openHomeMediaItem({
  required BuildContext context,
  required AudioService audioService,
  required HomeMediaCardItem item,
  void Function(String albumId)? onOpenAlbumDetail,
  void Function(String playlistId)? onOpenSmartPlaylist,
  VoidCallback? onOpenAlbums,
}) {
  final album = item.album;
  if (album != null && onOpenAlbumDetail != null) {
    onOpenAlbumDetail(album.id);
    return;
  }
  final pid = item.smartPlaylistId;
  if (pid != null && onOpenSmartPlaylist != null) {
    onOpenSmartPlaylist(pid);
    return;
  }
  if (item.track != null) {
    unawaited(audioService.play(track: item.track));
    return;
  }
  onOpenAlbums?.call();
}

/// Plays a [HomeQuickResumeItem] immediately from quick resume shortcuts.
Future<void> playQuickResumeItem({
  required BuildContext context,
  required AudioService audioService,
  required HomeQuickResumeItem item,
  LibraryIndexCache? libraryCache,
  Map<String, SmartPlaylistEvaluation> smartPlaylistEvals = const {},
}) => playHomeMediaItem(
  context: context,
  audioService: audioService,
  libraryCache: libraryCache,
  smartPlaylistEvals: smartPlaylistEvals,
  item: HomeMediaCardItem(
    id: item.id,
    title: item.title,
    subtitle: item.sourceLabel,
    track: item.track,
    album: item.album,
    smartPlaylistId: item.smartPlaylistId,
    sourceLabel: item.sourceLabel,
  ),
);

Future<void> _playCanonicalAlbum({
  ScaffoldMessengerState? messenger,
  required AudioService audioService,
  required CanonicalAlbumSummary album,
  LibraryIndexCache? libraryCache,
}) async {
  final queue = audioService.queue;
  final detail =
      libraryCache?.albumDetailsById[album.id] ??
      await audioService.getAlbumDetail(album.id);
  final ver = detail?.versions.where((v) => v.tracks.isNotEmpty).firstOrNull;
  var tracks = <TrackInfo>[];
  if (detail != null && ver != null) {
    tracks = ver.orderedTrackEntries.map((entry) {
      final vt = entry.track;
      final existing = queue.where((t) => t.id == vt.id).firstOrNull;
      if (existing != null) return existing;
      final ext = vt.externalTrackId;
      final hasUri = ext.contains('/') || ext.contains('\\') || ext.startsWith('http');
      return TrackInfo(
        id: vt.id,
        title: vt.title,
        artist: detail.artistName,
        album: detail.title,
        duration: Duration(milliseconds: vt.durationMs),
        format: AudioFormat(
          codec: AudioCodec.fromString(vt.codec),
          sampleRateHz: vt.sampleRateHz,
          bitDepth: vt.bitDepth,
          channels: 2,
          isDsd: ver.isDsd || vt.isDsd,
        ),
        providerName: ver.provider,
        trackNumber: vt.trackNumber,
        discNumber: vt.discNumber,
        coverUrl: detail.coverUrl,
        filePath: hasUri ? ext : null,
        albumGroupId: detail.id,
        preference: vt.preference,
      );
    }).toList(growable: false);
  }
  if (tracks.isEmpty) {
    final lower = album.title.toLowerCase();
    tracks = queue
        .where((t) => t.album == album.title || t.album.toLowerCase().startsWith(lower))
        .toList(growable: false);
  }
  if (tracks.isEmpty) {
    messenger?.showSnackBar(
      const SnackBar(content: Text('音樂庫中找不到此專輯的可播放曲目')),
    );
    return;
  }
  await audioService.playQueue(tracks, excludeBanned: true);
}
