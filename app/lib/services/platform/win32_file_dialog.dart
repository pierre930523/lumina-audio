import 'dart:ffi' as ffi;
import 'dart:isolate';

import 'package:ffi/ffi.dart';

// Win32 / COM constants for IFileOpenDialog.
const int _coInitApartmentThreaded = 0x2;
const int _coInitDisableOle1Dde = 0x4;
const int _clsCtxInprocServer = 0x1;
const int _rpcEChangedMode = -2147417850; // 0x80010106
const int _fosPickFolders = 0x00000020;
const int _fosForceFileSystem = 0x00000040;
const int _fosPathMustExist = 0x00000800;
const int _fosFileMustExist = 0x00001000;
const int _sigdnFileSysPath = 0x80058000;

final class _Guid extends ffi.Struct {
  @ffi.Uint32()
  external int data1;

  @ffi.Uint16()
  external int data2;

  @ffi.Uint16()
  external int data3;

  @ffi.Array(8)
  external ffi.Array<ffi.Uint8> data4;
}

final class _ComdlgFilterSpec extends ffi.Struct {
  external ffi.Pointer<Utf16> pszName;
  external ffi.Pointer<Utf16> pszSpec;
}

typedef _CoInitializeExNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> pvReserved,
  ffi.Uint32 dwCoInit,
);
typedef _CoInitializeExDart = int Function(
  ffi.Pointer<ffi.Void> pvReserved,
  int dwCoInit,
);

typedef _CoUninitializeNative = ffi.Void Function();
typedef _CoUninitializeDart = void Function();

typedef _CoCreateInstanceNative = ffi.Int32 Function(
  ffi.Pointer<_Guid> rclsid,
  ffi.Pointer<ffi.Void> pUnkOuter,
  ffi.Uint32 dwClsContext,
  ffi.Pointer<_Guid> riid,
  ffi.Pointer<ffi.Pointer<ffi.Void>> ppv,
);
typedef _CoCreateInstanceDart = int Function(
  ffi.Pointer<_Guid> rclsid,
  ffi.Pointer<ffi.Void> pUnkOuter,
  int dwClsContext,
  ffi.Pointer<_Guid> riid,
  ffi.Pointer<ffi.Pointer<ffi.Void>> ppv,
);

typedef _CoTaskMemFreeNative = ffi.Void Function(ffi.Pointer<ffi.Void> pv);
typedef _CoTaskMemFreeDart = void Function(ffi.Pointer<ffi.Void> pv);

// COM vtable method signatures.
typedef _ReleaseNative = ffi.Uint32 Function(ffi.Pointer<ffi.Void> self);
typedef _ReleaseDart = int Function(ffi.Pointer<ffi.Void> self);

typedef _ShowNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Void> hwndOwner,
);
typedef _ShowDart = int Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Void> hwndOwner,
);

typedef _SetFileTypesNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Uint32 cFileTypes,
  ffi.Pointer<_ComdlgFilterSpec> rgFilterSpec,
);
typedef _SetFileTypesDart = int Function(
  ffi.Pointer<ffi.Void> self,
  int cFileTypes,
  ffi.Pointer<_ComdlgFilterSpec> rgFilterSpec,
);

typedef _SetOptionsNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Uint32 fos,
);
typedef _SetOptionsDart = int Function(ffi.Pointer<ffi.Void> self, int fos);

typedef _GetOptionsNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Uint32> pfos,
);
typedef _GetOptionsDart = int Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Uint32> pfos,
);

typedef _SetTitleNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<Utf16> pszTitle,
);
typedef _SetTitleDart = int Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<Utf16> pszTitle,
);

typedef _GetResultNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Pointer<ffi.Void>> ppsi,
);
typedef _GetResultDart = int Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Pointer<ffi.Pointer<ffi.Void>> ppsi,
);

typedef _GetDisplayNameNative = ffi.Int32 Function(
  ffi.Pointer<ffi.Void> self,
  ffi.Uint32 sigdnName,
  ffi.Pointer<ffi.Pointer<Utf16>> ppszName,
);
typedef _GetDisplayNameDart = int Function(
  ffi.Pointer<ffi.Void> self,
  int sigdnName,
  ffi.Pointer<ffi.Pointer<Utf16>> ppszName,
);

void _fillGuid(
  _Guid guid,
  int d1,
  int d2,
  int d3,
  List<int> d4,
) {
  guid.data1 = d1;
  guid.data2 = d2;
  guid.data3 = d3;
  for (var i = 0; i < 8; i++) {
    guid.data4[i] = d4[i];
  }
}

ffi.Pointer<ffi.NativeFunction<T>> _vtableEntry<T extends Function>(
  ffi.Pointer<ffi.Void> comObj,
  int index,
) {
  final vtablePtr =
      comObj.cast<ffi.Pointer<ffi.Pointer<ffi.Void>>>().value;
  return (vtablePtr + index).value.cast<ffi.NativeFunction<T>>();
}

void _releaseComObject(ffi.Pointer<ffi.Void> comObj) {
  final release = _vtableEntry<_ReleaseNative>(comObj, 2)
      .asFunction<_ReleaseDart>();
  release(comObj);
}

/// Opens the native Win32 `IFileOpenDialog` inside a dedicated STA isolate so
/// it never blocks the Flutter UI thread or spawns PowerShell.
Future<String?> showWin32OpenDialog({
  required bool pickDirectory,
  String? title,
  List<(String label, String pattern)> filters = const [],
}) {
  final copiedFilters = List<(String, String)>.from(filters);
  return Isolate.run(
    () => _showWin32OpenDialogSync(
      pickDirectory: pickDirectory,
      title: title,
      filters: copiedFilters,
    ),
  );
}

String? _showWin32OpenDialogSync({
  required bool pickDirectory,
  String? title,
  required List<(String label, String pattern)> filters,
}) {
  final ole32 = ffi.DynamicLibrary.open('ole32.dll');
  final coInitializeEx = ole32
      .lookupFunction<_CoInitializeExNative, _CoInitializeExDart>(
        'CoInitializeEx',
      );
  final coUninitialize = ole32
      .lookupFunction<_CoUninitializeNative, _CoUninitializeDart>(
        'CoUninitialize',
      );
  final coCreateInstance = ole32
      .lookupFunction<_CoCreateInstanceNative, _CoCreateInstanceDart>(
        'CoCreateInstance',
      );
  final coTaskMemFree = ole32
      .lookupFunction<_CoTaskMemFreeNative, _CoTaskMemFreeDart>(
        'CoTaskMemFree',
      );

  final hrInit = coInitializeEx(
    ffi.nullptr,
    _coInitApartmentThreaded | _coInitDisableOle1Dde,
  );
  final shouldUninit = hrInit >= 0;
  if (hrInit < 0 && hrInit != _rpcEChangedMode) {
    return null;
  }

  final clsidPtr = calloc<_Guid>();
  final iidPtr = calloc<_Guid>();
  final ppDialog = calloc<ffi.Pointer<ffi.Void>>();
  final ppItem = calloc<ffi.Pointer<ffi.Void>>();
  final ppszPath = calloc<ffi.Pointer<Utf16>>();
  final pOptions = calloc<ffi.Uint32>();
  final nativeStrings = <ffi.Pointer<Utf16>>[];
  ffi.Pointer<_ComdlgFilterSpec> filterArray = ffi.nullptr;

  try {
    // CLSID_FileOpenDialog {DC1C5A9C-E88A-4DDE-A5A1-60F82A20AEF7}
    _fillGuid(
      clsidPtr.ref,
      0xDC1C5A9C,
      0xE88A,
      0x4DDE,
      const [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
    );
    // IID_IFileOpenDialog {D57C7288-D4AD-4768-BE02-9D969532D960}
    _fillGuid(
      iidPtr.ref,
      0xD57C7288,
      0xD4AD,
      0x4768,
      const [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
    );

    final hrCreate = coCreateInstance(
      clsidPtr,
      ffi.nullptr,
      _clsCtxInprocServer,
      iidPtr,
      ppDialog,
    );
    final dialog = ppDialog.value;
    if (hrCreate < 0 || dialog == ffi.nullptr) {
      return null;
    }

    final getOptions = _vtableEntry<_GetOptionsNative>(dialog, 10)
        .asFunction<_GetOptionsDart>();
    final setOptions = _vtableEntry<_SetOptionsNative>(dialog, 9)
        .asFunction<_SetOptionsDart>();
    if (getOptions(dialog, pOptions) >= 0) {
      final modeFlag = pickDirectory ? _fosPickFolders : _fosFileMustExist;
      setOptions(
        dialog,
        pOptions.value | _fosForceFileSystem | _fosPathMustExist | modeFlag,
      );
    }

    if (title != null && title.isNotEmpty) {
      final titlePtr = title.toNativeUtf16();
      nativeStrings.add(titlePtr);
      final setTitle = _vtableEntry<_SetTitleNative>(dialog, 17)
          .asFunction<_SetTitleDart>();
      setTitle(dialog, titlePtr);
    }

    if (!pickDirectory && filters.isNotEmpty) {
      filterArray = calloc<_ComdlgFilterSpec>(filters.length);
      for (var i = 0; i < filters.length; i++) {
        final (label, pattern) = filters[i];
        final namePtr = label.toNativeUtf16();
        final specPtr = pattern.toNativeUtf16();
        nativeStrings
          ..add(namePtr)
          ..add(specPtr);
        filterArray[i].pszName = namePtr;
        filterArray[i].pszSpec = specPtr;
      }
      final setFileTypes = _vtableEntry<_SetFileTypesNative>(dialog, 4)
          .asFunction<_SetFileTypesDart>();
      setFileTypes(dialog, filters.length, filterArray);
    }

    final show = _vtableEntry<_ShowNative>(dialog, 3).asFunction<_ShowDart>();
    if (show(dialog, ffi.nullptr) < 0) {
      return null;
    }

    final getResult = _vtableEntry<_GetResultNative>(dialog, 20)
        .asFunction<_GetResultDart>();
    if (getResult(dialog, ppItem) < 0 || ppItem.value == ffi.nullptr) {
      return null;
    }

    final getDisplayName = _vtableEntry<_GetDisplayNameNative>(ppItem.value, 5)
        .asFunction<_GetDisplayNameDart>();
    if (getDisplayName(ppItem.value, _sigdnFileSysPath, ppszPath) < 0 ||
        ppszPath.value == ffi.nullptr) {
      return null;
    }

    final selected = ppszPath.value.toDartString().trim();
    return selected.isEmpty ? null : selected;
  } catch (_) {
    return null;
  } finally {
    if (ppszPath.value != ffi.nullptr) {
      coTaskMemFree(ppszPath.value.cast<ffi.Void>());
    }
    if (ppItem.value != ffi.nullptr) {
      _releaseComObject(ppItem.value);
    }
    if (ppDialog.value != ffi.nullptr) {
      _releaseComObject(ppDialog.value);
    }
    for (final ptr in nativeStrings) {
      calloc.free(ptr);
    }
    if (filterArray != ffi.nullptr) {
      calloc.free(filterArray);
    }
    calloc.free(pOptions);
    calloc.free(ppszPath);
    calloc.free(ppItem);
    calloc.free(ppDialog);
    calloc.free(iidPtr);
    calloc.free(clsidPtr);
    if (shouldUninit) {
      coUninitialize();
    }
  }
}
