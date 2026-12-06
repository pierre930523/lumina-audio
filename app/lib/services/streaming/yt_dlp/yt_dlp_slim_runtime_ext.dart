part of '../yt_dlp_service.dart';

class _DetectedYtDlp {
  final String? path;
  final YtDlpBinarySource source;
  final String? version;
  final String? pythonPath;
  final String? zipappPath;

  const _DetectedYtDlp({
    required this.path,
    required this.source,
    required this.version,
    this.pythonPath,
    this.zipappPath,
  });
}

extension _YtDlpSlimRuntimeExt on YtDlpService {
  ({String pythonPath, String zipappPath})? _findSlimYtDlpInDir(String dir) {
    final pyzPath = _joinPath(dir, YtDlpService.ytDlpZipappName);
    if (!File(pyzPath).existsSync()) return null;

    final nestedPy = _joinPath(
      _joinPath(dir, 'python'),
      YtDlpService.pythonBinaryName,
    );
    if (File(nestedPy).existsSync()) {
      return (pythonPath: nestedPy, zipappPath: pyzPath);
    }
    final directPy = _joinPath(dir, YtDlpService.pythonBinaryName);
    if (File(directPy).existsSync()) {
      return (pythonPath: directPy, zipappPath: pyzPath);
    }
    return null;
  }

  bool _dirHasBundledRuntime(String dir) {
    return _findSlimYtDlpInDir(dir) != null ||
        File(_joinPath(dir, YtDlpService.ytDlpBinaryName)).existsSync() ||
        File(_joinPath(dir, YtDlpService.quickJsBinaryName)).existsSync() ||
        File(_joinPath(dir, YtDlpService.ffmpegBinaryName)).existsSync();
  }

  Future<String?> _probeSlimYtDlpVersion(String pythonPath, String pyzPath) {
    return _probeBinaryVersion(
      pythonPath,
      args: <String>['-I', '-X', 'utf8', pyzPath, '--version'],
      parser: YtDlpService.parseYtDlpVersionOutput,
    );
  }

  ({String executable, List<String> arguments}) _buildYtDlpInvocation(
    List<String> ytDlpArgs,
  ) {
    if (_status.isSlimZipapp) {
      return (
        executable: _status.pythonPath!,
        arguments: <String>[
          '-I',
          '-X',
          'utf8',
          _status.ytDlpZipappPath!,
          ...ytDlpArgs,
        ],
      );
    }
    return (
      executable: _status.ytDlpPath!,
      arguments: ytDlpArgs,
    );
  }

  Future<_DetectedYtDlp> _locateAndProbeYtDlpHybrid() async {
    final userSlim = _findSlimYtDlpInDir(userBinDir);
    final bundledSlim = _findSlimYtDlpInDir(bundledBinDir);
    final userExe = _joinPath(userBinDir, YtDlpService.ytDlpBinaryName);
    final bundledExe = _joinPath(bundledBinDir, YtDlpService.ytDlpBinaryName);

    final userCandidate = userSlim != null
        ? (
            path: userSlim.zipappPath,
            pythonPath: userSlim.pythonPath,
            zipappPath: userSlim.zipappPath,
          )
        : (File(userExe).existsSync()
              ? (path: userExe, pythonPath: null, zipappPath: null)
              : null);
    final bundledCandidate = bundledSlim != null
        ? (
            path: bundledSlim.zipappPath,
            pythonPath: bundledSlim.pythonPath,
            zipappPath: bundledSlim.zipappPath,
          )
        : (File(bundledExe).existsSync()
              ? (path: bundledExe, pythonPath: null, zipappPath: null)
              : null);

    Future<String?> probeCandidate(
      ({String path, String? pythonPath, String? zipappPath}) cand,
    ) {
      if (cand.pythonPath != null && cand.zipappPath != null) {
        return _probeSlimYtDlpVersion(cand.pythonPath!, cand.zipappPath!);
      }
      return _probeBinaryVersion(
        cand.path,
        args: const <String>['--version'],
        parser: YtDlpService.parseYtDlpVersionOutput,
      );
    }

    if (userCandidate != null && bundledCandidate != null) {
      final versions = await Future.wait<String?>(<Future<String?>>[
        probeCandidate(userCandidate),
        probeCandidate(bundledCandidate),
      ]);
      final userVer = versions[0];
      final bundledVer = versions[1];
      if (userVer != null &&
          bundledVer != null &&
          YtDlpService.compareVersionStrings(userVer, bundledVer) > 0) {
        return _DetectedYtDlp(
          path: userCandidate.path,
          source: YtDlpBinarySource.userUpdated,
          version: userVer,
          pythonPath: userCandidate.pythonPath,
          zipappPath: userCandidate.zipappPath,
        );
      }
      if (bundledVer != null || userVer == null) {
        return _DetectedYtDlp(
          path: bundledCandidate.path,
          source: YtDlpBinarySource.bundled,
          version: bundledVer,
          pythonPath: bundledCandidate.pythonPath,
          zipappPath: bundledCandidate.zipappPath,
        );
      }
      return _DetectedYtDlp(
        path: userCandidate.path,
        source: YtDlpBinarySource.userUpdated,
        version: userVer,
        pythonPath: userCandidate.pythonPath,
        zipappPath: userCandidate.zipappPath,
      );
    }

    if (userCandidate != null) {
      return _DetectedYtDlp(
        path: userCandidate.path,
        source: YtDlpBinarySource.userUpdated,
        version: await probeCandidate(userCandidate),
        pythonPath: userCandidate.pythonPath,
        zipappPath: userCandidate.zipappPath,
      );
    }

    if (bundledCandidate != null) {
      return _DetectedYtDlp(
        path: bundledCandidate.path,
        source: YtDlpBinarySource.bundled,
        version: await probeCandidate(bundledCandidate),
        pythonPath: bundledCandidate.pythonPath,
        zipappPath: bundledCandidate.zipappPath,
      );
    }

    final sysPath = _findInSystemPath(YtDlpService.ytDlpBinaryName);
    if (sysPath != null) {
      final version = await _probeBinaryVersion(
        sysPath,
        args: const <String>['--version'],
        parser: YtDlpService.parseYtDlpVersionOutput,
      );
      return _DetectedYtDlp(
        path: sysPath,
        source: YtDlpBinarySource.systemPath,
        version: version,
      );
    }

    return const _DetectedYtDlp(
      path: null,
      source: YtDlpBinarySource.missing,
      version: null,
    );
  }
}
