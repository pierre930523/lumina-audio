import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/models/protocol/protocol_models.dart';
import 'package:lumina_app/models/system_media_event.dart';
import 'package:lumina_app/services/desktop_window_controller.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/playback/mock_playback_backend.dart';
import 'package:lumina_app/services/playback/playback_controller.dart';
import 'package:lumina_app/services/system_media_controls_coordinator.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:material_ui/material_ui.dart';

class _RecordingMediaAudioService extends MockAudioService {
  final StreamController<SystemMediaControlEvent> mediaEventController =
      StreamController<SystemMediaControlEvent>.broadcast();

  final List<bool> enabledCalls = <bool>[];
  final List<Map<String, dynamic>> metadataCalls = <Map<String, dynamic>>[];
  final List<Map<String, dynamic>> playbackCalls = <Map<String, dynamic>>[];

  @override
  Stream<SystemMediaControlEvent> get systemMediaEventStream =>
      mediaEventController.stream;

  @override
  void setSystemMediaControlsEnabled(bool enabled) {
    enabledCalls.add(enabled);
  }

  @override
  void updateNativeMediaMetadata(Map<String, dynamic> payload) {
    metadataCalls.add(Map<String, dynamic>.from(payload));
  }

  @override
  void updateNativeMediaPlayback(Map<String, dynamic> payload) {
    playbackCalls.add(Map<String, dynamic>.from(payload));
  }

  @override
  void dispose() {
    mediaEventController.close();
    super.dispose();
  }
}

ProtocolTrackMetadata _protoTrack(String id, {int durationMs = 180000}) {
  return ProtocolTrackMetadata(
    trackId: id,
    providerId: 'local',
    title: 'Title $id',
    artist: 'Artist $id',
    album: 'Album $id',
    coverUrl: 'https://example.com/$id.jpg',
    durationMs: durationMs,
  );
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('SystemMediaControlEvent.tryParseJson', () {
    test('parses all supported actions and rejects malformed input', () {
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"play"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.play),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"pause"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.pause),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"toggle"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.toggle),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"next"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.next),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"previous"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.previous),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"stop"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.stop),
      );
      expect(
        SystemMediaControlEvent.tryParseJson('{"action":"raise"}'),
        const SystemMediaControlEvent(action: SystemMediaAction.raise),
      );
      expect(
        SystemMediaControlEvent.tryParseJson(
          '{"action":"seek_by","delta_ms":-5000}',
        ),
        const SystemMediaControlEvent(
          action: SystemMediaAction.seekBy,
          deltaMs: -5000,
        ),
      );
      expect(
        SystemMediaControlEvent.tryParseJson(
          '{"action":"set_position","position_ms":42500}',
        ),
        const SystemMediaControlEvent(
          action: SystemMediaAction.setPosition,
          positionMs: 42500,
        ),
      );
      expect(SystemMediaControlEvent.tryParseJson(''), isNull);
      expect(SystemMediaControlEvent.tryParseJson('not-json'), isNull);
      expect(SystemMediaControlEvent.tryParseJson('{"action":"bad"}'), isNull);
    });
  });

  group('SystemMediaControlsCoordinator', () {
    final List<MethodCall> windowCalls = <MethodCall>[];

    setUp(() {
      windowCalls.clear();
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), (
            MethodCall call,
          ) async {
            windowCalls.add(call);
            return null;
          });
    });

    tearDown(() {
      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
    });

    test('deduplicates metadata/playback and routes OS events + raise', () async {
      var now = 10000;
      final backend = MockPlaybackBackend(nowMs: () => now);
      final playbackController = PlaybackController(
        backend: backend,
        nowMs: () => now,
        enableAutoTicker: false,
        trackSwitchDebounce: Duration.zero,
        seekDebounce: Duration.zero,
      );
      final audioService = _RecordingMediaAudioService();
      final scaleController = UiScaleController();
      final windowController = DesktopWindowController(isSupportedOverride: true);

      final coordinator = SystemMediaControlsCoordinator(
        audioService: audioService,
        playbackController: playbackController,
        scaleController: scaleController,
        windowController: windowController,
        nowMs: () => now,
      );

      expect(audioService.enabledCalls, [true]);
      final t1 = _protoTrack('t1', durationMs: 200000);
      final t2 = _protoTrack('t2', durationMs: 240000);
      await playbackController.loadQueue([t1, t2], startIndex: 0, autoPlay: true);
      await Future<void>.delayed(Duration.zero);

      expect(audioService.metadataCalls.last['track_id'], 't1');
      expect(audioService.metadataCalls.last['title'], 'Title t1');
      expect(audioService.metadataCalls.last['cover_url'], 'https://example.com/t1.jpg');
      expect(audioService.playbackCalls.last['status'], 'playing');

      final metaCountBeforeSeek = audioService.metadataCalls.length;
      await playbackController.seek(const Duration(milliseconds: 50000));
      await Future<void>.delayed(Duration.zero);
      expect(audioService.metadataCalls.length, metaCountBeforeSeek);
      expect(audioService.playbackCalls.last['position_ms'], 50000);

      // Pause / Play / Next / Previous / SeekBy / SetPosition / Stop / Raise
      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.pause),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.status, PlaybackLifecycleState.paused);

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.play),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.status, PlaybackLifecycleState.playing);

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(
          action: SystemMediaAction.setPosition,
          positionMs: 75000,
        ),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.positionMs, 75000);

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(
          action: SystemMediaAction.seekBy,
          deltaMs: 10000,
        ),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.positionMs, 85000);

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.next),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.track?.trackId, 't2');

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.previous),
      );
      await playbackController.flush();
      await Future<void>.delayed(Duration.zero);
      expect(playbackController.currentState.track?.trackId, 't1');

      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.raise),
      );
      await Future<void>.delayed(Duration.zero);
      expect(windowCalls.map((c) => c.method), containsAll(['show', 'focus']));

      // Disable gating ignores incoming lock-screen/Bluetooth events.
      scaleController.setEnableSystemMediaControls(false);
      expect(audioService.enabledCalls.last, isFalse);
      audioService.mediaEventController.add(
        const SystemMediaControlEvent(action: SystemMediaAction.stop),
      );
      await playbackController.flush();
      expect(playbackController.currentState.status, PlaybackLifecycleState.playing);

      // Re-enabling pushes fresh metadata + playback and restores event handling.
      final metaCountBeforeReenable = audioService.metadataCalls.length;
      scaleController.setEnableSystemMediaControls(true);
      expect(audioService.enabledCalls.last, isTrue);
      expect(audioService.metadataCalls.length, greaterThan(metaCountBeforeReenable));

      coordinator.dispose();
      expect(audioService.playbackCalls.last['status'], 'stopped');

      await playbackController.dispose();
      await backend.dispose();
      scaleController.dispose();
      audioService.dispose();
    });
  });

  group('UiScaleController & GeneralSettingsPanel - System Media Controls', () {
    late Directory tempDir;
    late File prefsFile;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('sys_media_prefs_');
      prefsFile = File('${tempDir.path}${Platform.pathSeparator}ui_prefs.json');
    });

    tearDown(() {
      if (tempDir.existsSync()) {
        try {
          tempDir.deleteSync(recursive: true);
        } catch (_) {}
      }
    });

    test('persists enableSystemMediaControls with camelCase & invalid fallback', () async {
      final c1 = UiScaleController(prefsFileOverride: prefsFile);
      expect(c1.enableSystemMediaControls, isTrue);
      c1.setEnableSystemMediaControls(false);
      expect(c1.enableSystemMediaControls, isFalse);
      c1.dispose();

      final c2 = UiScaleController(prefsFileOverride: prefsFile);
      await c2.load();
      expect(c2.enableSystemMediaControls, isFalse);
      c2.dispose();

      prefsFile.writeAsStringSync(jsonEncode({'enableSystemMediaControls': false}));
      final c3 = UiScaleController(prefsFileOverride: prefsFile);
      await c3.load();
      expect(c3.enableSystemMediaControls, isFalse);
      c3.dispose();

      prefsFile.writeAsStringSync(jsonEncode({'enable_system_media_controls': 'bad'}));
      final c4 = UiScaleController(prefsFileOverride: prefsFile);
      await c4.load();
      expect(c4.enableSystemMediaControls, isTrue);
      c4.dispose();
    });

    testWidgets('GeneralSettingsPanel renders and toggles system media switch', (
      WidgetTester tester,
    ) async {
      tester.view.physicalSize = const Size(1280, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

      final audioService = MockAudioService();
      final scaleController = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(() {
        audioService.dispose();
        scaleController.dispose();
      });

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: GeneralSettingsPanel(
              audioService: audioService,
              scaleController: scaleController,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      final sw = find.byKey(const Key('switch_system_media_controls'));
      expect(sw, findsOneWidget);
      expect(scaleController.enableSystemMediaControls, isTrue);

      await tester.ensureVisible(sw);
      await tester.tap(sw);
      await tester.pumpAndSettle();

      expect(scaleController.enableSystemMediaControls, isFalse);
    });
  });
}
