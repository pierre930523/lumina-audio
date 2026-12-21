import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/playback_state.dart';
import 'package:lumina_app/models/protocol/protocol_models.dart';
import 'package:lumina_app/services/desktop_window/desktop_taskbar_bridge.dart';
import 'package:lumina_app/services/desktop_window_controller.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/playback/app_service_bootstrapper.dart';
import 'package:lumina_app/services/playback/mock_playback_backend.dart';
import 'package:lumina_app/services/playback/playback_controller.dart';

ProtocolTrackMetadata _protoTrack(String id, {int durationMs = 200000}) {
  return ProtocolTrackMetadata(
    trackId: id,
    providerId: 'local',
    title: 'Track $id',
    artist: 'Artist $id',
    album: 'Album $id',
    durationMs: durationMs,
    audioQuality: const AudioQualityInfo(
      codec: 'FLAC',
      sampleRateHz: 96000,
      bitDepth: 24,
      channels: 2,
    ),
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('DesktopWindowController - Taskbar MethodChannel', () {
    final List<MethodCall> calls = <MethodCall>[];

    setUp(() {
      calls.clear();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), (
            MethodCall call,
          ) async {
            calls.add(call);
            return null;
          });
    });

    tearDown(() {
      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
    });

    test('updateTaskbarButtons and updateTaskbarProgress send clamped payloads', () async {
      final controller = DesktopWindowController(isSupportedOverride: true);

      await controller.updateTaskbarButtons(isPlaying: true);
      expect(calls.last.method, equals('taskbarUpdateButtons'));
      expect(calls.last.arguments, equals({'isPlaying': true}));

      await controller.updateTaskbarProgress(
        state: TaskbarProgressState.normal,
        positionMs: 45000,
        durationMs: 180000,
      );
      expect(calls.last.method, equals('taskbarUpdateProgress'));
      expect(
        calls.last.arguments,
        equals({'state': 'normal', 'positionMs': 45000, 'durationMs': 180000}),
      );

      // Clamps out-of-range positions and negative durations safely.
      await controller.updateTaskbarProgress(
        state: TaskbarProgressState.paused,
        positionMs: 250000,
        durationMs: 180000,
      );
      expect(
        calls.last.arguments,
        equals({'state': 'paused', 'positionMs': 180000, 'durationMs': 180000}),
      );

      await controller.updateTaskbarProgress(
        state: TaskbarProgressState.none,
        positionMs: -10,
        durationMs: -5,
      );
      expect(
        calls.last.arguments,
        equals({'state': 'none', 'positionMs': 0, 'durationMs': 0}),
      );

      // No-op when unsupported.
      final unsupported = DesktopWindowController(isSupportedOverride: false);
      final countBefore = calls.length;
      await unsupported.updateTaskbarButtons(isPlaying: false);
      await unsupported.updateTaskbarProgress(
        state: TaskbarProgressState.normal,
        positionMs: 1000,
        durationMs: 2000,
      );
      expect(calls.length, equals(countBefore));
    });

    test('dispatches incoming onTaskbarButtonAction via MethodChannel', () async {
      final controller = DesktopWindowController(
        isSupportedOverride: true,
        installMethodHandler: false,
      );
      final actions = <String>[];
      controller.onTaskbarButtonAction = actions.add;

      await controller.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'previous'),
      );

      Future<void> sendNative(String method, [dynamic args]) async {
        final data = const StandardMethodCodec().encodeMethodCall(
          MethodCall(method, args),
        );
        await TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .handlePlatformMessage('lumina/window', data, (ByteData? _) {});
      }

      await sendNative('onTaskbarButtonAction', 'toggle_play_pause');
      await sendNative('onTaskbarButtonAction', 'next');

      expect(actions, equals(['previous', 'toggle_play_pause', 'next']));
    });
  });

  group('DesktopTaskbarBridge - PlaybackController Routing & Throttling', () {
    final List<MethodCall> calls = <MethodCall>[];

    setUp(() {
      calls.clear();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), (
            MethodCall call,
          ) async {
            calls.add(call);
            return null;
          });
    });

    tearDown(() {
      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
    });

    List<MethodCall> progressCalls() =>
        calls.where((c) => c.method == 'taskbarUpdateProgress').toList();

    List<MethodCall> buttonCalls() =>
        calls.where((c) => c.method == 'taskbarUpdateButtons').toList();

    test('routes button actions to PlaybackController and syncs Play/Pause icon', () async {
      var now = 10000;
      final backend = MockPlaybackBackend(nowMs: () => now);
      final playbackController = PlaybackController(
        backend: backend,
        nowMs: () => now,
        enableAutoTicker: false,
        trackSwitchDebounce: Duration.zero,
      );
      final windowController = DesktopWindowController(isSupportedOverride: true);
      final bridge = DesktopTaskbarBridge(
        windowController: windowController,
        playbackController: playbackController,
        nowMs: () => now,
      );

      final t1 = _protoTrack('t1', durationMs: 200000);
      final t2 = _protoTrack('t2', durationMs: 200000);
      await playbackController.loadQueue([t1, t2], startIndex: 0, autoPlay: true);
      await Future<void>.delayed(Duration.zero);

      expect(playbackController.currentState.status, PlaybackLifecycleState.playing);
      expect(playbackController.currentState.track?.trackId, 't1');
      expect(buttonCalls().last.arguments, {'isPlaying': true});

      // Toggle pause
      await windowController.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'toggle_play_pause'),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.status, PlaybackLifecycleState.paused);
      expect(buttonCalls().last.arguments, {'isPlaying': false});
      expect(progressCalls().last.arguments['state'], 'paused');

      // Toggle resume
      await windowController.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'toggle_play_pause'),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.status, PlaybackLifecycleState.playing);
      expect(buttonCalls().last.arguments, {'isPlaying': true});
      expect(progressCalls().last.arguments['state'], 'normal');

      // Next & Previous
      await windowController.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'next'),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.track?.trackId, 't2');

      await windowController.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'previous'),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.track?.trackId, 't1');

      bridge.dispose();
      expect(windowController.onTaskbarButtonAction, isNull);
      await playbackController.dispose();
      await backend.dispose();
    });

    test('throttles steady progress (>= 1% and >= 1000ms) and flushes seeks/stop immediately', () async {
      var now = 10000;
      final backend = MockPlaybackBackend(nowMs: () => now);
      final playbackController = PlaybackController(
        backend: backend,
        nowMs: () => now,
        enableAutoTicker: false,
        trackSwitchDebounce: Duration.zero,
        seekDebounce: Duration.zero,
      );
      final windowController = DesktopWindowController(isSupportedOverride: true);
      final positionStreamController = StreamController<Duration>.broadcast();
      final bridge = DesktopTaskbarBridge(
        windowController: windowController,
        playbackController: playbackController,
        positionStream: positionStreamController.stream,
        nowMs: () => now,
      );

      // Initial stopped/no-track state emits 'none' once.
      expect(progressCalls().length, 1);
      expect(progressCalls().last.arguments['state'], 'none');

      // Playing a 100,000ms track emits 'normal' at 0ms immediately.
      final track = _protoTrack('t100s', durationMs: 100000);
      await playbackController.play(track);
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 2);
      expect(
        progressCalls().last.arguments,
        {'state': 'normal', 'positionMs': 0, 'durationMs': 100000},
      );

      // 1. Sub-1% advance after >= 1000ms -> throttled (500ms / 100000ms = 0.5%).
      now += 1200;
      positionStreamController.add(const Duration(milliseconds: 500));
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 2);

      // 2. >= 1% advance (1500ms = 1.5%) BEFORE 1000ms from last send -> throttled.
      final trackShort = _protoTrack('t10s', durationMs: 10000);
      await playbackController.play(trackShort);
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 3); // Track change sent immediately

      now += 400; // < 1000ms
      positionStreamController.add(const Duration(milliseconds: 200)); // 2%
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 3); // Still throttled by 1s ceiling

      // 3. Once >= 1000ms AND >= 1% both hold -> emits once.
      now += 700; // total 1100ms since last send
      positionStreamController.add(const Duration(milliseconds: 300)); // 3%
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 4);
      expect(
        progressCalls().last.arguments,
        {'state': 'normal', 'positionMs': 300, 'durationMs': 10000},
      );

      // 4. Backward seek flushes immediately without waiting for 1000ms.
      now += 100;
      positionStreamController.add(const Duration(milliseconds: 100));
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 5);
      expect(progressCalls().last.arguments['positionMs'], 100);

      // 5. Stop clears progress immediately to 'none' and deduplicates repeat stop.
      await playbackController.stop();
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 6);
      expect(
        progressCalls().last.arguments,
        {'state': 'none', 'positionMs': 0, 'durationMs': 0},
      );

      await playbackController.stop();
      await Future<void>.delayed(Duration.zero);
      expect(progressCalls().length, 6);

      // Dispose stops listening and unbinds action callback.
      bridge.dispose();
      await positionStreamController.close();
      await playbackController.dispose();
      await backend.dispose();
    });
  });

  group('AppServiceBootstrapper - Taskbar Bridge Integration', () {
    final List<MethodCall> calls = <MethodCall>[];

    setUp(() {
      calls.clear();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), (
            MethodCall call,
          ) async {
            calls.add(call);
            return null;
          });
    });

    tearDown(() {
      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
    });

    test('createSession binds windowController taskbar actions to effective playback', () async {
      final audioService = MockAudioService();
      final windowController = DesktopWindowController(isSupportedOverride: true);
      final session = AppServiceBootstrapper.createSession(
        audioService: audioService,
        windowController: windowController,
      );

      expect(session.taskbarBridge, isNotNull);
      expect(session.playbackController, isNotNull);

      final firstTrack = audioService.queue.first;
      await session.effectiveAudioService.play(track: firstTrack);
      await Future<void>.delayed(Duration.zero);
      expect(
        session.effectiveAudioService.currentState.status,
        PlaybackStatus.playing,
      );

      await windowController.handleIncomingCall(
        const MethodCall('onTaskbarButtonAction', 'toggle_play_pause'),
      );
      await session.playbackController!.flush();
      await Future<void>.delayed(Duration.zero);
      expect(
        session.effectiveAudioService.currentState.status,
        PlaybackStatus.paused,
      );
      expect(
        calls.where((c) => c.method == 'taskbarUpdateProgress').last.arguments['state'],
        'paused',
      );

      session.dispose();
      expect(windowController.onTaskbarButtonAction, isNull);
      audioService.dispose();
    });
  });
}
