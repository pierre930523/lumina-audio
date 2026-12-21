import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/desktop_window_controller.dart';
import 'package:lumina_app/services/mock_audio_service.dart';
import 'package:lumina_app/services/ui_scale_controller.dart';
import 'package:lumina_app/services/wake_lock_coordinator.dart';
import 'package:lumina_app/ui/settings/general_settings_panel.dart';
import 'package:material_ui/material_ui.dart';

class _RecordingWakeLockAudioService extends MockAudioService {
  final List<int> wakeLockCalls = <int>[];

  @override
  void setWakeLockMode(int mode) => wakeLockCalls.add(mode);
}

Future<void> _flush() => Future<void>.delayed(Duration.zero);

void _safeDeleteDir(Directory dir) {
  if (!dir.existsSync()) return;
  try {
    dir.deleteSync(recursive: true);
  } catch (_) {}
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('UiScaleController - Wake Lock Preferences Persistence', () {
    late Directory tempDir;
    late File prefsFile;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('wake_lock_prefs_test_');
      prefsFile = File('${tempDir.path}${Platform.pathSeparator}ui_prefs.json');
    });

    tearDown(() => _safeDeleteDir(tempDir));

    test('defaults both wake-lock preferences to true', () {
      final ctrl = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(ctrl.dispose);
      expect(ctrl.preventSleepWhilePlaying, isTrue);
      expect(ctrl.keepScreenAwakeFullscreen, isTrue);
    });

    test('toggles, deduplicates notifications, and round-trips JSON', () async {
      final ctrl = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(ctrl.dispose);
      var notifications = 0;
      ctrl.addListener(() => notifications++);

      ctrl.setPreventSleepWhilePlaying(false);
      ctrl.setPreventSleepWhilePlaying(false);
      ctrl.setKeepScreenAwakeFullscreen(false);
      ctrl.setKeepScreenAwakeFullscreen(false);
      expect(ctrl.preventSleepWhilePlaying, isFalse);
      expect(ctrl.keepScreenAwakeFullscreen, isFalse);
      expect(notifications, equals(2));

      final saved =
          jsonDecode(prefsFile.readAsStringSync()) as Map<String, dynamic>;
      expect(saved['prevent_sleep_while_playing'], isFalse);
      expect(saved['keep_screen_awake_fullscreen'], isFalse);

      final reloaded = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(reloaded.dispose);
      await reloaded.load();
      expect(reloaded.preventSleepWhilePlaying, isFalse);
      expect(reloaded.keepScreenAwakeFullscreen, isFalse);

      final reloadedSync = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(reloadedSync.dispose);
      reloadedSync.loadSync();
      expect(reloadedSync.preventSleepWhilePlaying, isFalse);
      expect(reloadedSync.keepScreenAwakeFullscreen, isFalse);
    });

    test('supports camelCase fallback and defaults to true on invalid JSON', () async {
      prefsFile.parent.createSync(recursive: true);
      prefsFile.writeAsStringSync(
        jsonEncode({
          'scale': 1.0,
          'preventSleepWhilePlaying': false,
          'keepScreenAwakeFullscreen': false,
        }),
      );
      final ctrlCamel = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(ctrlCamel.dispose);
      await ctrlCamel.load();
      expect(ctrlCamel.preventSleepWhilePlaying, isFalse);
      expect(ctrlCamel.keepScreenAwakeFullscreen, isFalse);

      prefsFile.writeAsStringSync(
        jsonEncode({
          'prevent_sleep_while_playing': 'invalid',
          'keep_screen_awake_fullscreen': 123,
        }),
      );
      final ctrlBadTypes = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(ctrlBadTypes.dispose);
      await ctrlBadTypes.load();
      expect(ctrlBadTypes.preventSleepWhilePlaying, isTrue);
      expect(ctrlBadTypes.keepScreenAwakeFullscreen, isTrue);

      prefsFile.writeAsStringSync('{not valid json');
      final ctrlMalformed = UiScaleController(prefsFileOverride: prefsFile);
      addTearDown(ctrlMalformed.dispose);
      await ctrlMalformed.load();
      expect(ctrlMalformed.preventSleepWhilePlaying, isTrue);
      expect(ctrlMalformed.keepScreenAwakeFullscreen, isTrue);
    });
  });

  group('WakeLockCoordinator - State Transition Matrix', () {
    late Directory tempDir;
    late File prefsFile;
    late _RecordingWakeLockAudioService audioService;
    late DesktopWindowController windowController;
    late UiScaleController scaleController;
    late ValueNotifier<bool> nowPlayingExpanded;
    late WakeLockCoordinator coordinator;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('wake_lock_coord_test_');
      prefsFile = File('${tempDir.path}${Platform.pathSeparator}ui_prefs.json');
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), (
            MethodCall call,
          ) async {
            return call.method == 'isMaximized' ? false : null;
          });
      audioService = _RecordingWakeLockAudioService();
      windowController = DesktopWindowController(isSupportedOverride: true);
      scaleController = UiScaleController(prefsFileOverride: prefsFile);
      nowPlayingExpanded = ValueNotifier<bool>(false);
      coordinator = WakeLockCoordinator(
        audioService: audioService,
        windowController: windowController,
        scaleController: scaleController,
        isNowPlayingExpandedNotifier: nowPlayingExpanded,
      );
    });

    tearDown(() {
      coordinator.dispose();
      nowPlayingExpanded.dispose();
      scaleController.dispose();
      audioService.dispose();
      DesktopWindowController.instance = null;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(const MethodChannel('lumina/window'), null);
      _safeDeleteDir(tempDir);
    });

    test('covers full transition matrix and deduplicates identical modes', () async {
      expect(coordinator.currentMode, equals(WakeLockMode.none));
      expect(audioService.wakeLockCalls, isEmpty);

      // Idle -> Playing => system (1)
      await audioService.play();
      await _flush();
      expect(coordinator.currentMode, equals(WakeLockMode.system));
      expect(audioService.wakeLockCalls, equals([1]));

      // Repeated identical state emissions do NOT emit duplicate calls.
      await audioService.setVolume(0.5);
      await _flush();
      expect(audioService.wakeLockCalls, equals([1]));

      // Playing + focused + fullscreen => display (2)
      await windowController.setFullScreen(true);
      expect(coordinator.currentMode, equals(WakeLockMode.display));
      expect(audioService.wakeLockCalls, equals([1, 2]));

      // Window blur => system (1); focus regain => display (2)
      await windowController.handleIncomingCall(const MethodCall('onWindowBlur'));
      expect(coordinator.currentMode, equals(WakeLockMode.system));
      expect(audioService.wakeLockCalls, equals([1, 2, 1]));

      await windowController.handleIncomingCall(const MethodCall('onWindowFocus'));
      expect(coordinator.currentMode, equals(WakeLockMode.display));
      expect(audioService.wakeLockCalls, equals([1, 2, 1, 2]));

      // Toggle keepScreenAwakeFullscreen = false while fullscreen playing => system (1)
      scaleController.setKeepScreenAwakeFullscreen(false);
      expect(coordinator.currentMode, equals(WakeLockMode.system));
      expect(audioService.wakeLockCalls, equals([1, 2, 1, 2, 1]));

      scaleController.setKeepScreenAwakeFullscreen(true);
      expect(coordinator.currentMode, equals(WakeLockMode.display));
      expect(audioService.wakeLockCalls, equals([1, 2, 1, 2, 1, 2]));

      // Exit fullscreen => system (1)
      await windowController.setFullScreen(false);
      expect(coordinator.currentMode, equals(WakeLockMode.system));

      // Playing + focused + NowPlaying expanded => display (2); collapse => system (1)
      nowPlayingExpanded.value = true;
      expect(coordinator.currentMode, equals(WakeLockMode.display));
      nowPlayingExpanded.value = false;
      expect(coordinator.currentMode, equals(WakeLockMode.system));
      expect(
        audioService.wakeLockCalls,
        equals([1, 2, 1, 2, 1, 2, 1, 2, 1]),
      );

      // Minimize to tray while playing => none (0); restore => system (1)
      await windowController.hide();
      expect(coordinator.currentMode, equals(WakeLockMode.none));
      await windowController.show();
      expect(coordinator.currentMode, equals(WakeLockMode.system));
      expect(
        audioService.wakeLockCalls,
        equals([1, 2, 1, 2, 1, 2, 1, 2, 1, 0, 1]),
      );

      // Toggle preventSleepWhilePlaying = false while playing => none (0)
      scaleController.setPreventSleepWhilePlaying(false);
      expect(coordinator.currentMode, equals(WakeLockMode.none));
      scaleController.setPreventSleepWhilePlaying(true);
      expect(coordinator.currentMode, equals(WakeLockMode.system));

      // Pause / Stop => none (0)
      await audioService.pause();
      await _flush();
      expect(coordinator.currentMode, equals(WakeLockMode.none));

      await audioService.resume();
      await _flush();
      expect(coordinator.currentMode, equals(WakeLockMode.system));

      await audioService.stop();
      await _flush();
      expect(coordinator.currentMode, equals(WakeLockMode.none));
    });

    test('releaseForExit releases immediately and ignores subsequent updates', () async {
      await audioService.play();
      await _flush();
      expect(audioService.wakeLockCalls, equals([1]));

      coordinator.releaseForExit();
      expect(coordinator.currentMode, equals(WakeLockMode.none));
      expect(audioService.wakeLockCalls, equals([1, 0]));

      nowPlayingExpanded.value = true;
      await windowController.setFullScreen(true);
      await audioService.play();
      await _flush();
      coordinator.dispose();
      expect(audioService.wakeLockCalls, equals([1, 0]));
    });

    test('dispose releases active wake lock and detaches all listeners', () async {
      await audioService.play();
      await _flush();
      nowPlayingExpanded.value = true;
      expect(audioService.wakeLockCalls, equals([1, 2]));

      coordinator.dispose();
      expect(coordinator.currentMode, equals(WakeLockMode.none));
      expect(audioService.wakeLockCalls, equals([1, 2, 0]));

      nowPlayingExpanded.value = false;
      scaleController.setPreventSleepWhilePlaying(false);
      await audioService.pause();
      await _flush();
      expect(audioService.wakeLockCalls, equals([1, 2, 0]));
    });
  });

  group('GeneralSettingsPanel - Wake Lock Switches', () {
    late Directory tempDir;
    late File prefsFile;
    late MockAudioService audioService;
    late UiScaleController scaleController;

    setUp(() async {
      tempDir = await Directory.systemTemp.createTemp('wake_lock_ui_test_');
      prefsFile = File('${tempDir.path}${Platform.pathSeparator}ui_prefs.json');
      audioService = MockAudioService();
      scaleController = UiScaleController(prefsFileOverride: prefsFile);
    });

    tearDown(() {
      audioService.dispose();
      scaleController.dispose();
      _safeDeleteDir(tempDir);
    });

    testWidgets('renders both switches with expected keys/titles and persists toggles', (
      WidgetTester tester,
    ) async {
      tester.view.physicalSize = const Size(1280, 1000);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);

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

      final sleepSwitch = find.byKey(
        const Key('switch_prevent_sleep_while_playing'),
      );
      final screenSwitch = find.byKey(
        const Key('switch_keep_screen_awake_fullscreen'),
      );
      expect(sleepSwitch, findsOneWidget);
      expect(screenSwitch, findsOneWidget);
      expect(find.text('播放時防止系統休眠'), findsOneWidget);
      expect(find.text('全螢幕與沉浸播放頁防止螢幕熄滅'), findsOneWidget);

      await tester.ensureVisible(sleepSwitch);
      await tester.tap(sleepSwitch);
      await tester.pumpAndSettle();
      expect(scaleController.preventSleepWhilePlaying, isFalse);

      await tester.ensureVisible(screenSwitch);
      await tester.tap(screenSwitch);
      await tester.pumpAndSettle();
      expect(scaleController.keepScreenAwakeFullscreen, isFalse);

      final saved =
          jsonDecode(prefsFile.readAsStringSync()) as Map<String, dynamic>;
      expect(saved['prevent_sleep_while_playing'], isFalse);
      expect(saved['keep_screen_awake_fullscreen'], isFalse);
    });
  });
}
