import 'package:flutter_test/flutter_test.dart';
import 'package:lumina_app/services/library_settings_controller.dart';
import 'package:lumina_app/services/platform/file_picker_service.dart';
import 'package:lumina_app/services/platform/platform_env.dart';

class _FakeFilePickerAdapter implements FilePickerAdapter {
  String? nextFile;
  String? nextDir;
  String? lastTitle;
  List<FilePickerFilter> lastFilters = const [];

  @override
  Future<String?> pickFile({
    String? title,
    List<FilePickerFilter> filters = const [],
  }) async {
    lastTitle = title;
    lastFilters = filters;
    return nextFile;
  }

  @override
  Future<String?> pickDirectory({String? title}) async {
    lastTitle = title;
    return nextDir;
  }
}

void main() {
  group('FilePickerService & PlatformEnv', () {
    test('PlatformFilePickerAdapter returns null safely under FLUTTER_TEST', () async {
      const adapter = PlatformFilePickerAdapter();
      expect(await adapter.pickFile(title: 'File'), isNull);
      expect(await adapter.pickDirectory(title: 'Folder'), isNull);
    });

    test('FilePickerService delegates pickAudioFile, pickFile, and pickDirectory', () async {
      final fake = _FakeFilePickerAdapter()
        ..nextFile = r'C:\Music\Demo.flac'
        ..nextDir = r'C:\Music';
      final service = FilePickerService(adapter: fake);

      final audio = await service.pickAudioFile(title: 'Choose Audio');
      expect(audio, r'C:\Music\Demo.flac');
      expect(fake.lastTitle, 'Choose Audio');
      expect(fake.lastFilters, [
        FilePickerFilter.audioFiles,
        FilePickerFilter.allFiles,
      ]);

      final dir = await service.pickDirectory(title: 'Choose Folder');
      expect(dir, r'C:\Music');
      expect(fake.lastTitle, 'Choose Folder');

      final anyFile = await service.pickFile(
        title: 'Any',
        filters: const [FilePickerFilter.allFiles],
      );
      expect(anyFile, r'C:\Music\Demo.flac');
      expect(fake.lastTitle, 'Any');
      expect(fake.lastFilters, [FilePickerFilter.allFiles]);
    });

    test('FilePickerFilter.toWin32Spec formats extensions correctly', () {
      expect(
        FilePickerFilter.audioFiles.toWin32Spec(),
        '*.mp3;*.m4a;*.m4b;*.flac;*.wav;*.ogg;*.opus;*.aac',
      );
      expect(FilePickerFilter.allFiles.toWin32Spec(), '*.*');
      const mixed = FilePickerFilter(
        label: 'Mixed',
        extensions: ['.flac', '*.wav', 'mp3'],
      );
      expect(mixed.toWin32Spec(), '*.flac;*.wav;*.mp3');
    });

    test('PlatformEnv.basenameWithoutExtension handles Windows and POSIX paths', () {
      expect(
        PlatformEnv.basenameWithoutExtension(r'C:\Music\Artist\Track 01.flac'),
        'Track 01',
      );
      expect(
        PlatformEnv.basenameWithoutExtension('/music/My.Song.mp3'),
        'My.Song',
      );
      expect(PlatformEnv.basenameWithoutExtension(''), '');
    });

    test('LibrarySettingsController.pickFolderNative delegates to FilePickerService', () async {
      final fake = _FakeFilePickerAdapter()..nextDir = r'D:\HiRes';
      final ctrl = LibrarySettingsController(
        filePicker: FilePickerService(adapter: fake),
      );
      addTearDown(ctrl.dispose);

      final chosen = await ctrl.pickFolderNative();
      expect(chosen, r'D:\HiRes');
      expect(fake.lastTitle, isNotNull);
    });
  });
}
