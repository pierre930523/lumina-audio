import '../models/local_ipc_models.dart';

/// Optional native Local Socket IPC host capability implemented by desktop FFI services.
abstract interface class LocalIpcHostService {
  Stream<LocalIpcIncomingRequest> get localIpcRequestStream;

  bool startLocalIpcServer({String? socketNameOverride});

  void stopLocalIpcServer();

  void completeLocalIpcRequest(int requestId, LocalIpcResponse response);

  List<Map<String, dynamic>> probeLocalAudioFiles(List<String> paths);
}
