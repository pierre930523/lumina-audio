import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/streaming/yt_dlp_service.dart';

class _FakeProcess implements Process {
  final StreamController<List<int>> _stdoutCtrl = StreamController<List<int>>();
  final StreamController<List<int>> _stderrCtrl = StreamController<List<int>>();
  final Completer<int> _exitCompleter = Completer<int>();

  _FakeProcess.immediate({int exitCode = 0, String stdoutText = ''}) {
    scheduleMicrotask(() {
      if (stdoutText.isNotEmpty) _stdoutCtrl.add(utf8.encode(stdoutText));
      unawaited(_stdoutCtrl.close());
      unawaited(_stderrCtrl.close());
      _exitCompleter.complete(exitCode);
    });
  }

  @override
  int get pid => 9999;
  @override
  Future<int> get exitCode => _exitCompleter.future;
  @override
  Stream<List<int>> get stdout => _stdoutCtrl.stream;
  @override
  Stream<List<int>> get stderr => _stderrCtrl.stream;
  @override
  IOSink get stdin => throw UnimplementedError();
  @override
  bool kill([ProcessSignal signal = ProcessSignal.sigterm]) => true;
}

void main() {
  test('YtDlpService detects slim python-embed + pyz + QuickJS and invokes with -I -X utf8', () async {
    final tempRoot = await Directory.systemTemp.createTemp('lumina_slim_dart_');
    addTearDown(() async {
      if (tempRoot.existsSync()) await tempRoot.delete(recursive: true);
    });

    final bundledDir = Directory('${tempRoot.path}\\bin')..createSync();
    final pyDir = Directory('${bundledDir.path}\\python')..createSync();
    final pyExe = File('${pyDir.path}\\python.exe')..writeAsStringSync('py');
    final pyzFile = File('${bundledDir.path}\\yt-dlp-youtube.pyz')..writeAsStringSync('pyz');
    final qjsFile = File('${bundledDir.path}\\qjs.exe')..writeAsStringSync('qjs');

    final calls = <({String exe, List<String> args})>[];
    final service = YtDlpService(
      userBinDir: '${tempRoot.path}\\user',
      bundledBinDir: bundledDir.path,
      pathEnv: '',
      processStarter: (exe, args, {workingDirectory, environment, includeParentEnvironment = true, runInShell = false, mode = ProcessStartMode.normal}) async {
        calls.add((exe: exe, args: args));
        if (exe == pyExe.path && args.contains('--version')) {
          return _FakeProcess.immediate(stdoutText: '2026.12.06\n');
        }
        if (exe == qjsFile.path && args.contains('--version')) {
          return _FakeProcess.immediate(stdoutText: '0.18.0\n');
        }
        return _FakeProcess.immediate(
          stdoutText: jsonEncode({
            'id': 'fJ9rUzIMcZQ',
            'url': 'https://cdn.example.test/audio.webm?expire=1893456000',
            'ext': 'webm',
            'acodec': 'opus',
            'abr': 160,
          }),
        );
      },
    );

    final status = await service.initialize();
    expect(status.isSlimZipapp, isTrue);
    expect(status.ytDlpVersion, equals('2026.12.06'));
    expect(status.isQuickJsAvailable, isTrue);
    expect(status.quickJsVersion, equals('0.18.0'));

    final resolved = await service.resolveVideo('fJ9rUzIMcZQ', playRequestId: 1);
    expect(resolved.url, contains('cdn.example.test'));

    final resolveCall = calls.last;
    expect(resolveCall.exe, equals(pyExe.path));
    expect(resolveCall.args.take(3).toList(), equals(['-I', '-X', 'utf8']));
    expect(resolveCall.args[3], equals(pyzFile.path));
    expect(resolveCall.args, contains('quickjs:${qjsFile.path}'));
    expect(resolveCall.args, isNot(contains('--ffmpeg-location')));
  });
}
