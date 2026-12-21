part of 'local_ipc_coordinator.dart';

extension _LocalIpcCoordinatorHelpers on LocalIpcCoordinator {
  ({List<String> paths, String mode}) _extractStartupFiles(List<String> args) {
    if (args.isEmpty) {
      return (paths: const <String>[], mode: 'play_now');
    }
    var mode = 'play_now';
    var literalOnly = false;
    final paths = <String>[];
    for (final raw in args) {
      final arg = raw.trim();
      if (arg.isEmpty) continue;
      if (!literalOnly && arg == '--') {
        literalOnly = true;
        continue;
      }
      if (!literalOnly && arg.startsWith('-')) {
        if (arg == '--enqueue' ||
            arg == '-e' ||
            arg == '--append' ||
            arg == '-a') {
          mode = 'enqueue';
        } else if (arg == '--play-next') {
          mode = 'play_next';
        }
        continue;
      }
      if (!literalOnly && _isKnownNonFileSubcommand(arg)) {
        continue;
      }
      final decoded = _decodePathOrFileUri(arg);
      if (decoded.isNotEmpty) {
        paths.add(decoded);
      }
    }
    return (paths: paths, mode: mode);
  }

  bool _isKnownNonFileSubcommand(String arg) => switch (arg) {
    'play' ||
    'pause' ||
    'toggle' ||
    'next' ||
    'prev' ||
    'previous' ||
    'stop' ||
    'current' ||
    'now' ||
    'status' ||
    'queue' ||
    'wakeup' ||
    'open' ||
    'help' => true,
    _ => false,
  };

  String _decodePathOrFileUri(String raw) {
    final uri = Uri.tryParse(raw);
    if (uri != null && uri.scheme.toLowerCase() == 'file') {
      try {
        return uri.toFilePath(windows: Platform.isWindows);
      } catch (_) {}
    }
    return raw;
  }

  String _normalizeLookupPath(String path) =>
      Platform.isWindows ? path.trim().toLowerCase() : path.trim();

  TrackInfo _buildTrackFromProbe(String path, Map<String, dynamic>? meta) {
    final fileName = path.split(RegExp(r'[/\\]')).last;
    final dotIdx = fileName.lastIndexOf('.');
    final stem = dotIdx > 0 ? fileName.substring(0, dotIdx) : fileName;
    final ext = dotIdx > 0 && dotIdx + 1 < fileName.length
        ? fileName.substring(dotIdx + 1)
        : null;
    final title = (meta?['title']?.toString().trim().isNotEmpty ?? false)
        ? meta!['title'].toString().trim()
        : (stem.isEmpty ? 'Unknown Title' : stem);
    final artist = (meta?['artist']?.toString().trim().isNotEmpty ?? false)
        ? meta!['artist'].toString().trim()
        : 'Unknown Artist';
    final album = meta?['album']?.toString() ?? '';
    final durationMs = (meta?['duration_ms'] as num?)?.toInt() ?? 0;
    final codecStr = meta?['codec']?.toString() ?? ext;

    return TrackInfo(
      id: 'cli:${Uri.encodeComponent(path)}',
      title: title,
      artist: artist,
      album: album,
      duration: Duration(milliseconds: durationMs < 0 ? 0 : durationMs),
      format: AudioFormat(
        codec: AudioCodec.fromString(codecStr),
        sampleRateHz: (meta?['sample_rate_hz'] as num?)?.toInt() ?? 44100,
        bitDepth: (meta?['bit_depth'] as num?)?.toInt() ?? 16,
        channels: (meta?['channels'] as num?)?.toInt() ?? 2,
      ),
      providerName: 'Local Library',
      filePath: path,
    );
  }

  Map<String, dynamic> _buildCurrentData() {
    final st = playbackController.currentState;
    final track = st.track;
    final durationMs = st.durationMs > 0
        ? st.durationMs
        : (track?.durationMs ?? 0);
    final posMs = playbackController.currentPosition.inMilliseconds;
    final clampedPos = (durationMs > 0 && posMs > durationMs)
        ? durationMs
        : (posMs < 0 ? 0 : posMs);
    final queue = audioService.queue;
    var queueIdx = -1;
    if (track != null) {
      queueIdx = queue.indexWhere((t) => t.id == track.trackId);
    }

    return <String, dynamic>{
      'status': st.status.name,
      'track': track == null ? null : _trackSummaryJson(track),
      'position_ms': clampedPos,
      'duration_ms': durationMs,
      'volume_percent': (st.volume.clamp(0.0, 1.0) * 100.0).round(),
      'is_muted': st.isMuted,
      'repeat_mode': audioService.repeatMode.name,
      'shuffle': audioService.shuffle,
      'queue_index': queueIdx >= 0 ? queueIdx : null,
      'queue_length': queue.length,
    };
  }

  Map<String, dynamic> _buildQueueData() {
    final queue = audioService.queue;
    final activeId =
        playbackController.currentState.track?.trackId ??
        audioService.currentState.track?.id;
    int? currentIdx;
    if (activeId != null) {
      final idx = queue.indexWhere((t) => t.id == activeId);
      if (idx >= 0) currentIdx = idx;
    }
    return <String, dynamic>{
      'current_index': currentIdx,
      'total': queue.length,
      'repeat_mode': audioService.repeatMode.name,
      'shuffle': audioService.shuffle,
      'items': <Map<String, dynamic>>[
        for (var i = 0; i < queue.length; i++)
          <String, dynamic>{
            'index': i,
            'is_current': currentIdx == i,
            'track': _legacyTrackSummaryJson(queue[i]),
          },
      ],
    };
  }

  Map<String, dynamic> _trackSummaryJson(ProtocolTrackMetadata t) =>
      <String, dynamic>{
        'id': t.trackId,
        'title': t.title,
        'artist': t.artist,
        'album': t.album,
        'duration_ms': t.durationMs,
        if (t.uri != null) 'path': t.uri,
        if (t.audioQuality != null) 'codec': t.audioQuality!.codec,
        if (t.audioQuality != null)
          'sample_rate_hz': t.audioQuality!.sampleRateHz,
        if (t.audioQuality != null) 'bit_depth': t.audioQuality!.bitDepth,
      };

  Map<String, dynamic> _legacyTrackSummaryJson(TrackInfo t) => <String, dynamic>{
    'id': t.id,
    'title': t.title,
    'artist': t.artist,
    'album': t.album,
    'duration_ms': t.duration.inMilliseconds,
    if (t.filePath != null) 'path': t.filePath,
    'codec': t.format.codec.name,
    'sample_rate_hz': t.format.sampleRateHz,
    'bit_depth': t.format.bitDepth,
  };
}
