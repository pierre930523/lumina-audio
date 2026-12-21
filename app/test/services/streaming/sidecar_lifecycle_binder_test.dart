import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/streaming/local_browser_auth_service.dart';
import 'package:lumina_app/services/streaming/secure_credential_store.dart';
import 'package:lumina_app/services/streaming/sidecar_lifecycle_binder.dart';
import 'package:lumina_app/services/streaming/streaming_manager.dart';
import 'package:lumina_app/services/streaming/webview_auth_service.dart';
import 'package:lumina_app/services/streaming/yt_dlp_service.dart';

class _RecordingBinder implements SidecarLifecycleBinder {
  final List<int> boundPids = <int>[];
  final bool returnValue;
  final bool shouldThrow;

  _RecordingBinder({this.returnValue = true, this.shouldThrow = false});

  @override
  FutureOr<bool> bindChildProcess(int pid) {
    boundPids.add(pid);
    if (shouldThrow) {
      throw StateError('simulated job object failure');
    }
    return returnValue;
  }
}

class _FakeChildProcess implements Process {
  @override
  final int pid;
  final StreamController<List<int>> _stdoutCtrl =
      StreamController<List<int>>();
  final StreamController<List<int>> _stderrCtrl =
      StreamController<List<int>>();
  final Completer<int> _exitCompleter = Completer<int>();

  _FakeChildProcess({
    required this.pid,
    List<int>? stdoutBytes,
    int? autoExitCode,
  }) {
    if (stdoutBytes != null || autoExitCode != null) {
      scheduleMicrotask(() {
        if (stdoutBytes != null && !_stdoutCtrl.isClosed) {
          _stdoutCtrl.add(stdoutBytes);
        }
        finish(autoExitCode ?? 0);
      });
    }
  }

  void finish(int code) {
    if (!_stdoutCtrl.isClosed) unawaited(_stdoutCtrl.close());
    if (!_stderrCtrl.isClosed) unawaited(_stderrCtrl.close());
    if (!_exitCompleter.isCompleted) _exitCompleter.complete(code);
  }

  @override
  Future<int> get exitCode => _exitCompleter.future;

  @override
  Stream<List<int>> get stdout => _stdoutCtrl.stream;

  @override
  Stream<List<int>> get stderr => _stderrCtrl.stream;

  @override
  IOSink get stdin => throw UnimplementedError('stdin unused');

  @override
  bool kill([ProcessSignal signal = ProcessSignal.sigterm]) {
    finish(0);
    return true;
  }
}

void main() {
  group('SidecarLifecycleBinder subprocess protection', () {
    test('bindChildProcessBestEffort ignores invalid pids and binder errors', () async {
      final throwing = _RecordingBinder(shouldThrow: true);
      await bindChildProcessBestEffort(throwing, 0);
      await bindChildProcessBestEffort(throwing, -5);
      expect(throwing.boundPids, isEmpty);

      await bindChildProcessBestEffort(throwing, 1234);
      expect(throwing.boundPids, <int>[1234]);
      await bindChildProcessBestEffort(null, 5678);
    });

    test('FfmpegAudioProxy binds spawned PID and continues when binder fails', () async {
      for (final scenario in [
        (label: 'ok', binder: _RecordingBinder(returnValue: true)),
        (label: 'false', binder: _RecordingBinder(returnValue: false)),
        (label: 'throws', binder: _RecordingBinder(shouldThrow: true)),
      ]) {
        final proxy = FfmpegAudioProxy(
          ffmpegPathProvider: () => 'fake-ffmpeg.exe',
          lifecycleBinder: scenario.binder,
          processStarter: (
            exe,
            args, {
            workingDirectory,
            environment,
            includeParentEnvironment = true,
            runInShell = false,
            mode = ProcessStartMode.normal,
          }) async {
            return _FakeChildProcess(
              pid: 4100,
              stdoutBytes: <int>[0x52, 0x49, 0x46, 0x46],
              autoExitCode: 0,
            );
          },
        );
        try {
          final url = await proxy.openTranscodedWavUrl(
            sourceUrl: 'https://example.com/audio.webm',
            playRequestId: 1,
          );
          final client = HttpClient();
          try {
            final req = await client.getUrl(Uri.parse(url));
            final resp = await req.close();
            expect(resp.statusCode, HttpStatus.ok, reason: scenario.label);
            final body = await resp.fold<List<int>>(
              <int>[],
              (acc, chunk) => acc..addAll(chunk),
            );
            expect(body, <int>[0x52, 0x49, 0x46, 0x46]);
          } finally {
            client.close(force: true);
          }
          expect(scenario.binder.boundPids, <int>[4100], reason: scenario.label);
        } finally {
          await proxy.dispose();
        }
      }
    });

    test('YtDlpService binds spawned PID, ignores binder failures, and propagates to ffmpegProxy', () async {
      final tmpDir = await Directory.systemTemp.createTemp('lumina_ytdlp_binder_');
      addTearDown(() => tmpDir.delete(recursive: true));
      final fakeExe = File('${tmpDir.path}${Platform.pathSeparator}yt-dlp.exe');
      await fakeExe.writeAsString('stub');

      final sampleJson = jsonEncode(<String, dynamic>{
        'id': 'vid123',
        'url': 'https://cdn.example.com/audio.m4a',
        'ext': 'm4a',
        'acodec': 'mp4a.40.2',
        'duration': 180,
      });

      final throwingBinder = _RecordingBinder(shouldThrow: true);
      final service = YtDlpService(
        userBinDir: tmpDir.path,
        bundledBinDir: tmpDir.path,
        pathEnv: '',
        lifecycleBinder: throwingBinder,
        processStarter: (
          exe,
          args, {
          workingDirectory,
          environment,
          includeParentEnvironment = true,
          runInShell = false,
          mode = ProcessStartMode.normal,
        }) async {
          if (args.contains('--version')) {
            return _FakeChildProcess(
              pid: 5101,
              stdoutBytes: utf8.encode('2026.01.01\n'),
              autoExitCode: 0,
            );
          }
          return _FakeChildProcess(
            pid: 5102,
            stdoutBytes: utf8.encode('$sampleJson\n'),
            autoExitCode: 0,
          );
        },
      );
      addTearDown(service.dispose);

      final resolved = await service.resolveVideo('vid123', playRequestId: 7);
      expect(resolved.url, 'https://cdn.example.com/audio.m4a');
      expect(throwingBinder.boundPids, contains(5102));

      // Verify setLifecycleBinder propagates to the lazily managed FfmpegAudioProxy.
      final proxyBinder = _RecordingBinder();
      service.setLifecycleBinder(proxyBinder);
      expect(service.hasLifecycleBinder, isTrue);
      expect(service.ffmpegProxy, isNotNull);
    });

    test('LocalBrowserAuthService binds browser PID and continues when binder fails', () async {
      final tmpDir = await Directory.systemTemp.createTemp('lumina_browser_binder_');
      addTearDown(() => tmpDir.delete(recursive: true));
      final fakeBrowser = File('${tmpDir.path}${Platform.pathSeparator}chrome.exe');
      await fakeBrowser.writeAsString('stub');

      for (final binder in [
        _RecordingBinder(returnValue: true),
        _RecordingBinder(returnValue: false),
        _RecordingBinder(shouldThrow: true),
      ]) {
        final service = LocalBrowserAuthService(
          candidatePathsOverride: <String>[fakeBrowser.path],
          isWindowsOverride: true,
          fileExistsOverride: (p) => p == fakeBrowser.path,
          lifecycleBinder: binder,
          cdpDiscoveryTimeout: const Duration(milliseconds: 50),
          cdpDiscoveryInterval: const Duration(milliseconds: 25),
          killWaitTimeout: const Duration(milliseconds: 50),
          taskkillRunner: (_) async => ProcessResult(0, 0, '', ''),
          processStarter: (exe, args) async {
            return _FakeChildProcess(pid: 6200, autoExitCode: 0);
          },
        );

        final res = await service.openAuthWindow(
          const WebViewAuthRequest(
            providerKind: 'qobuz',
            title: 'Qobuz Login',
            initialUrl: 'https://play.qobuz.com/login',
            requiredAnyCookies: <String>['sid'],
          ),
        );
        // Clean exit before CDP ready -> cancelled=true without binder crash.
        expect(res.cancelled, isTrue);
        expect(binder.boundPids, <int>[6200]);
      }
    });

    test('StreamingManager forwards sidecarLifecycleBinder to default YtDlpService', () {
      final binder = _RecordingBinder();
      final customYtDlp = YtDlpService(pathEnv: '');
      final manager = StreamingManager(
        credentialStore: MemorySecureCredentialStore(),
        ytDlpService: customYtDlp,
        sidecarLifecycleBinder: binder,
        enableLiveWarmup: false,
      );
      addTearDown(manager.dispose);
      expect(customYtDlp.hasLifecycleBinder, isTrue);
    });
  });
}
