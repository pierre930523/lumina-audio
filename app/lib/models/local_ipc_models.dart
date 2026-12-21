import 'dart:convert';

class LocalIpcIncomingRequest {
  final int requestId;
  final String commandType;
  final Map<String, dynamic> command;

  const LocalIpcIncomingRequest({
    required this.requestId,
    required this.commandType,
    required this.command,
  });

  static LocalIpcIncomingRequest? tryParseJson(
    int requestId,
    String rawJson,
  ) {
    if (requestId <= 0 || rawJson.trim().isEmpty) return null;
    try {
      final decoded = jsonDecode(rawJson);
      if (decoded is! Map) return null;
      final rawCmd = decoded['command'];
      if (rawCmd is! Map) return null;
      final cmdMap = Map<String, dynamic>.from(rawCmd);
      final cmdType =
          decoded['command_type']?.toString() ??
          cmdMap['type']?.toString() ??
          '';
      if (cmdType.isEmpty) return null;
      return LocalIpcIncomingRequest(
        requestId: requestId,
        commandType: cmdType,
        command: cmdMap,
      );
    } catch (_) {
      return null;
    }
  }
}

class LocalIpcResponse {
  final bool ok;
  final String command;
  final String? message;
  final Map<String, dynamic>? data;
  final String? error;
  final String? code;

  const LocalIpcResponse({
    required this.ok,
    required this.command,
    this.message,
    this.data,
    this.error,
    this.code,
  });

  factory LocalIpcResponse.ok(
    String command, {
    String? message,
    Map<String, dynamic>? data,
  }) => LocalIpcResponse(
    ok: true,
    command: command,
    message: message,
    data: data,
  );

  factory LocalIpcResponse.error(
    String command, {
    required String code,
    required String error,
  }) => LocalIpcResponse(
    ok: false,
    command: command,
    code: code,
    error: error,
  );

  Map<String, dynamic> toJson() => <String, dynamic>{
    'ok': ok,
    'command': command,
    'message': ?message,
    'data': ?data,
    'error': ?error,
    'code': ?code,
  };
}
