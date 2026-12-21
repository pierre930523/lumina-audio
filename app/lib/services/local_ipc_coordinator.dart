import 'dart:async';
import 'dart:io';

import '../models/audio_format.dart';
import '../models/local_ipc_models.dart';
import '../models/playback_state.dart';
import '../models/protocol/protocol_models.dart';
import 'audio_service.dart';
import 'desktop_window_controller.dart';
import 'local_ipc_host_service.dart';
import 'playback/playback_controller.dart';

part 'local_ipc_helpers.dart';

/// Coordinates incoming Local Socket IPC commands (`open_files`, transport,
/// volume, seek, `current`, `queue`, `wakeup`) and cold-launch file arguments.
class LocalIpcCoordinator {
  final AudioService audioService;
  final PlaybackController playbackController;
  final DesktopWindowController? windowController;
  final LocalIpcHostService? ipcHost;
  final List<String> initialArgs;

  StreamSubscription<LocalIpcIncomingRequest>? _reqSub;
  Future<void> _serialChain = Future<void>.value();
  bool _handledStartupArgs = false;
  bool _disposed = false;

  LocalIpcCoordinator({
    required this.audioService,
    required this.playbackController,
    this.windowController,
    LocalIpcHostService? ipcHost,
    this.initialArgs = const <String>[],
    bool autoStartServer = true,
  }) : ipcHost =
           ipcHost ??
           (audioService is LocalIpcHostService
               ? audioService as LocalIpcHostService
               : null) {
    final host = this.ipcHost;
    if (host != null) {
      _reqSub = host.localIpcRequestStream.listen(_enqueueIncomingRequest);
      if (autoStartServer) {
        host.startLocalIpcServer();
      }
    }
  }

  void _enqueueIncomingRequest(LocalIpcIncomingRequest req) {
    if (_disposed) return;
    _serialChain = _serialChain
        .then((_) async {
          if (_disposed) return;
          final resp = await handleCommand(req.commandType, req.command);
          if (!_disposed) {
            ipcHost?.completeLocalIpcRequest(req.requestId, resp);
          }
        })
        .catchError((_) {
          if (!_disposed) {
            ipcHost?.completeLocalIpcRequest(
              req.requestId,
              LocalIpcResponse.error(
                req.commandType,
                code: 'internal',
                error: 'Unexpected IPC execution error',
              ),
            );
          }
        });
  }

  Future<void> handleStartupArgsIfNeeded() async {
    if (_disposed || _handledStartupArgs) return;
    _handledStartupArgs = true;
    final parsed = _extractStartupFiles(initialArgs);
    if (parsed.paths.isEmpty) return;
    await handleCommand('open_files', <String, dynamic>{
      'type': 'open_files',
      'paths': parsed.paths,
      'mode': parsed.mode,
      'focus': false,
    });
  }

  Future<LocalIpcResponse> handleCommand(
    String commandType,
    Map<String, dynamic> command,
  ) async {
    switch (commandType) {
      case 'wakeup':
        _wakeWindow();
        return LocalIpcResponse.ok('wakeup', message: 'Window woken up');
      case 'play':
        final st = playbackController.currentState;
        if (st.status == PlaybackLifecycleState.paused) {
          await playbackController.resume();
        } else if (st.status == PlaybackLifecycleState.playing ||
            st.status == PlaybackLifecycleState.loading ||
            st.status == PlaybackLifecycleState.buffering) {
          return LocalIpcResponse.ok('play', message: 'Already playing');
        } else {
          await playbackController.togglePlayPause();
        }
        return LocalIpcResponse.ok('play', message: 'Playing');
      case 'pause':
        await playbackController.pause();
        return LocalIpcResponse.ok('pause', message: 'Paused');
      case 'toggle':
        await playbackController.togglePlayPause();
        final nextSt = playbackController.currentState.status;
        final label = nextSt == PlaybackLifecycleState.paused ? 'Paused' : 'Playing';
        return LocalIpcResponse.ok('toggle', message: label);
      case 'next':
        await playbackController.next();
        return LocalIpcResponse.ok('next', message: 'Skipped to next track');
      case 'previous':
        await playbackController.previous();
        return LocalIpcResponse.ok('previous', message: 'Skipped to previous track');
      case 'stop':
        await playbackController.stop();
        return LocalIpcResponse.ok('stop', message: 'Stopped');
      case 'volume':
        return _handleVolume(command);
      case 'seek':
        return _handleSeek(command);
      case 'current':
        return LocalIpcResponse.ok('current', data: _buildCurrentData());
      case 'queue':
        return LocalIpcResponse.ok('queue', data: _buildQueueData());
      case 'open_files':
        return _handleOpenFiles(command);
      default:
        return LocalIpcResponse.error(
          commandType,
          code: 'unknown_command',
          error: 'Unsupported IPC command: $commandType',
        );
    }
  }

  Future<LocalIpcResponse> _handleVolume(Map<String, dynamic> command) async {
    final action = command['action'];
    final curState = playbackController.currentState;
    final currentPct = (curState.volume.clamp(0.0, 1.0) * 100.0).round();

    var targetPct = currentPct;
    var shouldMutate = false;
    if (action is Map) {
      final mode = action['mode']?.toString();
      if (mode == 'set') {
        final pct = (action['percent'] as num?)?.toInt();
        if (pct == null) {
          return LocalIpcResponse.error(
            'volume',
            code: 'invalid_argument',
            error: 'Missing volume percent',
          );
        }
        targetPct = pct.clamp(0, 100);
        shouldMutate = true;
      } else if (mode == 'delta') {
        final delta = (action['delta_percent'] as num?)?.toInt();
        if (delta == null) {
          return LocalIpcResponse.error(
            'volume',
            code: 'invalid_argument',
            error: 'Missing volume delta',
          );
        }
        targetPct = (currentPct + delta).clamp(0, 100);
        shouldMutate = true;
      }
    }

    if (shouldMutate) {
      await playbackController.setVolume(targetPct / 100.0);
    }

    final updated = playbackController.currentState;
    final actualPct = shouldMutate
        ? targetPct
        : (updated.volume.clamp(0.0, 1.0) * 100.0).round();
    return LocalIpcResponse.ok(
      'volume',
      message: 'Volume: $actualPct%',
      data: <String, dynamic>{
        'volume_percent': actualPct,
        'is_muted': updated.isMuted,
      },
    );
  }

  Future<LocalIpcResponse> _handleSeek(Map<String, dynamic> command) async {
    final action = command['action'];
    if (action is! Map) {
      return LocalIpcResponse.error(
        'seek',
        code: 'invalid_argument',
        error: 'Missing seek action',
      );
    }
    final state = playbackController.currentState;
    final durationMs = state.durationMs > 0
        ? state.durationMs
        : (state.track?.durationMs ?? 0);
    final currentPosMs = playbackController.currentPosition.inMilliseconds;
    final mode = action['mode']?.toString();

    var targetMs = currentPosMs;
    if (mode == 'absolute') {
      final rawPos = (action['position_ms'] as num?)?.toInt();
      if (rawPos == null) {
        return LocalIpcResponse.error(
          'seek',
          code: 'invalid_argument',
          error: 'Missing seek position_ms',
        );
      }
      targetMs = rawPos < 0 ? 0 : rawPos;
    } else if (mode == 'relative') {
      final deltaMs = (action['delta_ms'] as num?)?.toInt();
      if (deltaMs == null) {
        return LocalIpcResponse.error(
          'seek',
          code: 'invalid_argument',
          error: 'Missing seek delta_ms',
        );
      }
      targetMs = currentPosMs + deltaMs;
      if (targetMs < 0) targetMs = 0;
    } else {
      return LocalIpcResponse.error(
        'seek',
        code: 'invalid_argument',
        error: 'Invalid seek mode: $mode',
      );
    }

    if (durationMs > 0 && targetMs > durationMs) {
      targetMs = durationMs;
    }
    await playbackController.seek(Duration(milliseconds: targetMs));
    return LocalIpcResponse.ok(
      'seek',
      data: <String, dynamic>{
        'position_ms': targetMs,
        'duration_ms': durationMs,
      },
    );
  }

  Future<LocalIpcResponse> _handleOpenFiles(
    Map<String, dynamic> command,
  ) async {
    final rawPaths = command['paths'];
    if (rawPaths is! List || rawPaths.isEmpty) {
      return LocalIpcResponse.error(
        'open_files',
        code: 'invalid_argument',
        error: 'Expected at least one file path',
      );
    }
    final paths = rawPaths
        .map((e) => _decodePathOrFileUri(e.toString().trim()))
        .where((p) => p.isNotEmpty)
        .toList(growable: false);
    if (paths.isEmpty) {
      return LocalIpcResponse.error(
        'open_files',
        code: 'invalid_argument',
        error: 'Expected at least one non-empty file path',
      );
    }

    final mode = command['mode']?.toString() ?? 'play_now';
    final focus = command['focus'] == true;
    final probed = ipcHost?.probeLocalAudioFiles(paths) ?? const [];
    final probedByPath = <String, Map<String, dynamic>>{
      for (final item in probed)
        if (item['path'] != null) item['path'].toString(): item,
    };

    final tracks = <TrackInfo>[];
    final missing = <String>[];
    final libraryByPath = <String, TrackInfo>{
      for (final t in audioService.libraryTracks)
        if (t.filePath != null && t.filePath!.trim().isNotEmpty)
          _normalizeLookupPath(t.filePath!): t,
    };

    for (final path in paths) {
      final meta = probedByPath[path];
      final exists = meta != null
          ? (meta['exists'] == true)
          : File(path).existsSync();
      if (!exists) {
        missing.add(path);
        continue;
      }
      final existingLibTrack = libraryByPath[_normalizeLookupPath(path)];
      if (existingLibTrack != null) {
        tracks.add(existingLibTrack);
        continue;
      }
      tracks.add(_buildTrackFromProbe(path, meta));
    }

    if (tracks.isEmpty) {
      return LocalIpcResponse.error(
        'open_files',
        code: 'file_not_found',
        error: 'File not found: ${missing.join(', ')}',
      );
    }

    if (mode == 'enqueue') {
      await audioService.enqueueTracks(
        tracks,
        excludeBanned: false,
        playNext: false,
      );
    } else if (mode == 'play_next') {
      await audioService.enqueueTracks(
        tracks,
        excludeBanned: false,
        playNext: true,
      );
    } else {
      await audioService.playQueue(
        tracks,
        startIndex: 0,
        excludeBanned: false,
      );
    }

    if (focus) {
      _wakeWindow();
    }

    final acceptedPaths = tracks
        .map((t) => t.filePath ?? t.id)
        .toList(growable: false);
    final verb = mode == 'play_now' ? 'Playing' : 'Queued';
    return LocalIpcResponse.ok(
      'open_files',
      message: '$verb ${tracks.length} track(s)',
      data: <String, dynamic>{
        'mode': mode,
        'count': tracks.length,
        'paths': acceptedPaths,
        if (missing.isNotEmpty) 'missing': missing,
      },
    );
  }

    void _wakeWindow() {
    final wc = windowController;
    if (wc == null) return;
    final cb = wc.onSingleInstanceWakeup;
    if (cb != null) {
      cb();
      return;
    }
    unawaited(wc.show().then((_) => wc.focus()));
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    unawaited(_reqSub?.cancel());
    _reqSub = null;
    ipcHost?.stopLocalIpcServer();
  }
}
