import 'dart:async';
import 'dart:ffi' as ffi;
import 'dart:io';

typedef _SidecarAssignJobNative = ffi.Int32 Function(ffi.Uint32);
typedef _SidecarAssignJobDart = int Function(int);

/// Platform lifecycle binder attaching a spawned child process to its parent
/// so host crashes never leak orphan subprocesses.
abstract interface class SidecarLifecycleBinder {
  FutureOr<bool> bindChildProcess(int pid);
}

/// Best-effort helper invoking [binder.bindChildProcess] without letting
/// binding failures interrupt subprocess execution.
Future<void> bindChildProcessBestEffort(
  SidecarLifecycleBinder? binder,
  int pid,
) async {
  if (binder == null || pid <= 0) return;
  try {
    await binder.bindChildProcess(pid);
  } catch (_) {}
}

/// Production lifecycle binder delegating Windows Job Object assignment
/// (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) to Rust `core_ffi`.
/// On macOS/POSIX, parent-child cleanup relies on parent-lifetime pipe EOF
/// or process-group teardown.
class FfiSidecarLifecycleBinder implements SidecarLifecycleBinder {
  final ffi.DynamicLibrary? Function() _libraryProvider;

  ffi.DynamicLibrary? _boundLib;
  _SidecarAssignJobDart? _assignJobFn;

  FfiSidecarLifecycleBinder({required this._libraryProvider});

  @override
  bool bindChildProcess(int pid) {
    if (pid <= 0) return false;
    if (!Platform.isWindows) {
      return true;
    }
    final lib = _libraryProvider();
    if (lib == null) return false;
    if (!identical(lib, _boundLib) || _assignJobFn == null) {
      try {
        _assignJobFn =
            lib.lookupFunction<_SidecarAssignJobNative, _SidecarAssignJobDart>(
          'lumina_sidecar_assign_job',
        );
        _boundLib = lib;
      } catch (_) {
        return false;
      }
    }
    try {
      return _assignJobFn!(pid) == 0;
    } catch (_) {
      return false;
    }
  }
}
