import 'dart:async';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/audio_format.dart';
import 'package:lumina_app/models/local_ipc_models.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/protocol/protocol_models.dart';
import 'package:lumina_app/services/desktop_window_controller.dart';
import 'package:lumina_app/services/local_ipc_coordinator.dart';
import 'package:lumina_app/services/local_ipc_host_service.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/playback/ffi_playback_backend.dart';
import 'package:lumina_app/services/playback/playback_controller.dart';

class _FakeLocalIpcHost implements LocalIpcHostService {
  final StreamController<LocalIpcIncomingRequest> _controller =
      StreamController<LocalIpcIncomingRequest>.broadcast();
  final Map<int, LocalIpcResponse> completed = <int, LocalIpcResponse>{};
  bool started = false;
  bool stopped = false;

  @override
  Stream<LocalIpcIncomingRequest> get localIpcRequestStream => _controller.stream;

  @override
  bool startLocalIpcServer({String? socketNameOverride}) {
    started = true;
    return true;
  }

  @override
  void stopLocalIpcServer() {
    stopped = true;
  }

  @override
  void completeLocalIpcRequest(int requestId, LocalIpcResponse response) {
    completed[requestId] = response;
  }

  @override
  List<Map<String, dynamic>> probeLocalAudioFiles(List<String> paths) {
    return <Map<String, dynamic>>[
      for (final p in paths)
        <String, dynamic>{
          'path': p,
          'exists': File(p).existsSync(),
          if (File(p).existsSync()) 'title': 'Probed ${p.split(RegExp(r'[/\\]')).last}',
          if (File(p).existsSync()) 'artist': 'CLI Artist',
          if (File(p).existsSync()) 'album': 'CLI Album',
          if (File(p).existsSync()) 'duration_ms': 185000,
          if (File(p).existsSync()) 'codec': 'flac',
          if (File(p).existsSync()) 'sample_rate_hz': 96000,
          if (File(p).existsSync()) 'bit_depth': 24,
        },
    ];
  }

  void emitRaw(int requestId, String rawJson) {
    final parsed = LocalIpcIncomingRequest.tryParseJson(requestId, rawJson);
    if (parsed != null) {
      _controller.add(parsed);
    }
  }

  Future<void> close() => _controller.close();
}

void main() {
  late Directory tempDir;
  late File song1;
  late File song2;
  late MockAudioService audioService;
  late FfiPlaybackBackend backend;
  late PlaybackController playbackController;
  late DesktopWindowController windowController;
  late _FakeLocalIpcHost ipcHost;

  setUp(() async {
    tempDir = await Directory.systemTemp.createTemp('lumina_ipc_test_');
    song1 = File('${tempDir.path}${Platform.pathSeparator}01_first.flac')
      ..writeAsBytesSync(const [1, 2, 3]);
    song2 = File('${tempDir.path}${Platform.pathSeparator}02_second.flac')
      ..writeAsBytesSync(const [4, 5, 6]);

    audioService = MockAudioService();
    await audioService.playQueue(<TrackInfo>[
      const TrackInfo(
        id: 't-init',
        title: 'Initial Track',
        artist: 'Initial Artist',
        album: 'Initial Album',
        duration: Duration(seconds: 200),
        format: AudioFormat(
          codec: AudioCodec.flac,
          sampleRateHz: 44100,
          bitDepth: 16,
          channels: 2,
        ),
      ),
    ]);
    backend = FfiPlaybackBackend(audioService: audioService);
    playbackController = PlaybackController(
      backend: backend,
      enableAutoTicker: false,
      seekDebounce: Duration.zero,
      volumeDebounce: Duration.zero,
      trackSwitchDebounce: Duration.zero,
    );
    windowController = DesktopWindowController(
      isSupportedOverride: true,
      installMethodHandler: false,
    );
    ipcHost = _FakeLocalIpcHost();
  });

  tearDown(() async {
    await ipcHost.close();
    await playbackController.dispose();
    await backend.dispose();
    audioService.dispose();
    if (tempDir.existsSync()) {
      await tempDir.delete(recursive: true);
    }
  });

  test('executes transport, volume, seek, current, and queue IPC commands without stealing focus', () async {
    var wakeups = 0;
    windowController.onSingleInstanceWakeup = () => wakeups++;

    final coordinator = LocalIpcCoordinator(
      audioService: audioService,
      playbackController: playbackController,
      windowController: windowController,
      ipcHost: ipcHost,
    );
    expect(ipcHost.started, isTrue);

    final pauseResp = await coordinator.handleCommand('pause', const {});
    expect(pauseResp.ok, isTrue);
    expect(
      playbackController.currentState.status,
      PlaybackLifecycleState.paused,
    );

    final playResp = await coordinator.handleCommand('play', const {});
    expect(playResp.ok, isTrue);
    expect(
      playbackController.currentState.status,
      PlaybackLifecycleState.playing,
    );

    final volSet = await coordinator.handleCommand('volume', {
      'action': {'mode': 'set', 'percent': 65},
    });
    expect(volSet.ok, isTrue);
    expect(volSet.data?['volume_percent'], 65);

    final volDelta = await coordinator.handleCommand('volume', {
      'action': {'mode': 'delta', 'delta_percent': -10},
    });
    expect(volDelta.ok, isTrue);
    expect(volDelta.data?['volume_percent'], 55);

    final seekAbs = await coordinator.handleCommand('seek', {
      'action': {'mode': 'absolute', 'position_ms': 42000},
    });
    expect(seekAbs.ok, isTrue);
    expect(seekAbs.data?['position_ms'], 42000);

    final curResp = await coordinator.handleCommand('current', const {});
    expect(curResp.ok, isTrue);
    expect(curResp.data?['track']['title'], 'Initial Track');
    expect(curResp.data?['volume_percent'], 55);

    final qResp = await coordinator.handleCommand('queue', const {});
    expect(qResp.ok, isTrue);
    expect(qResp.data?['total'], 1);

    expect(wakeups, 0);

    // Incoming stream dispatch completes native request ID
    ipcHost.emitRaw(77, '{"version":1,"command_type":"wakeup","command":{"type":"wakeup"}}');
    await pumpEventQueue();
    expect(wakeups, 1);
    expect(ipcHost.completed[77]?.ok, isTrue);

    coordinator.dispose();
    expect(ipcHost.stopped, isTrue);
  });

  test('open_files supports play_now, enqueue, and missing-file errors', () async {
    var wakeups = 0;
    windowController.onSingleInstanceWakeup = () => wakeups++;

    final coordinator = LocalIpcCoordinator(
      audioService: audioService,
      playbackController: playbackController,
      windowController: windowController,
      ipcHost: ipcHost,
      autoStartServer: false,
    );

    final playResp = await coordinator.handleCommand('open_files', {
      'paths': [song1.path],
      'mode': 'play_now',
      'focus': true,
    });
    expect(playResp.ok, isTrue);
    expect(wakeups, 1);
    expect(audioService.currentState.track?.filePath, song1.path);
    expect(audioService.queue.length, 1);

    final enqResp = await coordinator.handleCommand('open_files', {
      'paths': [song2.path],
      'mode': 'enqueue',
      'focus': false,
    });
    expect(enqResp.ok, isTrue);
    expect(wakeups, 1);
    expect(audioService.queue.length, 2);
    expect(audioService.queue[1].filePath, song2.path);

    final missingResp = await coordinator.handleCommand('open_files', {
      'paths': ['${tempDir.path}${Platform.pathSeparator}missing.flac'],
      'mode': 'play_now',
      'focus': true,
    });
    expect(missingResp.ok, isFalse);
    expect(missingResp.code, 'file_not_found');

    coordinator.dispose();
  });

  test('handleStartupArgsIfNeeded ignores Flutter engine flags and opens startup files once', () async {
    final coordinator = LocalIpcCoordinator(
      audioService: audioService,
      playbackController: playbackController,
      windowController: windowController,
      ipcHost: ipcHost,
      initialArgs: [
        '--observatory-port=8181',
        '--enqueue',
        song2.path,
      ],
      autoStartServer: false,
    );

    await coordinator.handleStartupArgsIfNeeded();
    expect(audioService.queue.length, 2);
    expect(audioService.queue.last.filePath, song2.path);

    // Idempotent second call
    await coordinator.handleStartupArgsIfNeeded();
    expect(audioService.queue.length, 2);

    coordinator.dispose();
  });
}
