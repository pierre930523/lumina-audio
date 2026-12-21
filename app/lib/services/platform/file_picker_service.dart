import 'dart:io';

import 'package:flutter/foundation.dart';

import 'platform_env.dart';
import 'win32_file_dialog.dart';

/// File-type filter passed to [FilePickerService.pickFile].
class FilePickerFilter {
  final String label;
  final List<String> extensions;

  const FilePickerFilter({required this.label, required this.extensions});

  static const FilePickerFilter audioFiles = FilePickerFilter(
    label: 'Audio Files',
    extensions: ['mp3', 'm4a', 'm4b', 'flac', 'wav', 'ogg', 'opus', 'aac'],
  );

  static const FilePickerFilter allFiles = FilePickerFilter(
    label: 'All Files',
    extensions: ['*'],
  );

  /// Formats extensions as a Win32 `COMDLG_FILTERSPEC` pattern (e.g. `*.mp3;*.flac`).
  String toWin32Spec() {
    if (extensions.isEmpty) return '*.*';
    return extensions
        .map((raw) {
          final cleaned = raw.trim().replaceFirst(RegExp(r'^\*?\.' ), '');
          if (cleaned.isEmpty || cleaned == '*') return '*.*';
          return '*.$cleaned';
        })
        .join(';');
  }
}

/// Platform abstraction for native file/directory open dialogs.
abstract interface class FilePickerAdapter {
  Future<String?> pickFile({
    String? title,
    List<FilePickerFilter> filters = const [],
  });

  Future<String?> pickDirectory({String? title});
}

/// Default OS adapter:
/// - Windows: native Win32 `IFileOpenDialog` via FFI (zero PowerShell cold start).
/// - macOS: `osascript` extension point.
/// - Linux: `zenity` extension point.
class PlatformFilePickerAdapter implements FilePickerAdapter {
  const PlatformFilePickerAdapter();

  @override
  Future<String?> pickFile({
    String? title,
    List<FilePickerFilter> filters = const [],
  }) async {
    if (kIsWeb || PlatformEnv.isFlutterTest) return null;
    if (PlatformEnv.isWindows) {
      return showWin32OpenDialog(
        pickDirectory: false,
        title: title,
        filters: [
          for (final f in filters) (f.label, f.toWin32Spec()),
        ],
      );
    }
    if (PlatformEnv.isMacOS) {
      return _pickOnMacOs(pickDirectory: false, title: title);
    }
    if (PlatformEnv.isLinux) {
      return _pickOnLinux(pickDirectory: false, title: title, filters: filters);
    }
    return null;
  }

  @override
  Future<String?> pickDirectory({String? title}) async {
    if (kIsWeb || PlatformEnv.isFlutterTest) return null;
    if (PlatformEnv.isWindows) {
      return showWin32OpenDialog(pickDirectory: true, title: title);
    }
    if (PlatformEnv.isMacOS) {
      return _pickOnMacOs(pickDirectory: true, title: title);
    }
    if (PlatformEnv.isLinux) {
      return _pickOnLinux(pickDirectory: true, title: title);
    }
    return null;
  }

  static Future<String?> _pickOnMacOs({
    required bool pickDirectory,
    String? title,
  }) async {
    try {
      final safePrompt = title?.replaceAll('"', '\\"');
      final promptClause = (safePrompt != null && safePrompt.isNotEmpty)
          ? ' with prompt "$safePrompt"'
          : '';
      final script = pickDirectory
          ? 'POSIX path of (choose folder$promptClause)'
          : 'POSIX path of (choose file$promptClause)';
      final res = await Process.run('osascript', ['-e', script]);
      if (res.exitCode == 0) {
        final chosen = res.stdout.toString().trim();
        if (chosen.isNotEmpty) return chosen;
      }
    } catch (_) {}
    return null;
  }

  static Future<String?> _pickOnLinux({
    required bool pickDirectory,
    String? title,
    List<FilePickerFilter> filters = const [],
  }) async {
    try {
      final args = <String>['--file-selection'];
      if (pickDirectory) args.add('--directory');
      if (title != null && title.isNotEmpty) {
        args.add('--title=$title');
      }
      if (!pickDirectory) {
        for (final f in filters) {
          final pattern = f.toWin32Spec().replaceAll(';', ' ');
          args.add('--file-filter=${f.label} | $pattern');
        }
      }
      final res = await Process.run('zenity', args);
      if (res.exitCode == 0) {
        final chosen = res.stdout.toString().trim();
        if (chosen.isNotEmpty) return chosen;
      }
    } catch (_) {}
    return null;
  }
}

/// Cross-platform file and directory picker service.
class FilePickerService {
  static FilePickerService instance = FilePickerService();

  static void resetInstance() {
    instance = FilePickerService();
  }

  final FilePickerAdapter _adapter;

  FilePickerService({FilePickerAdapter? adapter})
      : _adapter = adapter ?? const PlatformFilePickerAdapter();

  Future<String?> pickFile({
    String? title,
    List<FilePickerFilter> filters = const [],
  }) {
    return _adapter.pickFile(title: title, filters: filters);
  }

  Future<String?> pickAudioFile({String? title}) {
    return _adapter.pickFile(
      title: title,
      filters: const [FilePickerFilter.audioFiles, FilePickerFilter.allFiles],
    );
  }

  Future<String?> pickDirectory({String? title}) {
    return _adapter.pickDirectory(title: title);
  }
}
