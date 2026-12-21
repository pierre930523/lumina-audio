import 'package:material_ui/material_ui.dart';

import '../theme/lumina_tokens.dart';
import 'settings_widgets.dart';

typedef RemoteServerConnectionTester =
    Future<Map<String, dynamic>> Function(Map<String, dynamic> config);
typedef RemoteServerConfigSaver = Future<bool> Function(Map<String, dynamic> config);

/// Reusable Frosted-Glass configuration form for self-hosted lossless servers
/// (OpenSubsonic / Navidrome and Jellyfin).
class SelfHostedServerForm extends StatefulWidget {
  final String kind;
  final String urlHint;
  final RemoteServerConnectionTester onTestConnection;
  final RemoteServerConfigSaver onSave;

  const SelfHostedServerForm({
    super.key,
    required this.kind,
    required this.urlHint,
    required this.onTestConnection,
    required this.onSave,
  });

  @override
  State<SelfHostedServerForm> createState() => _SelfHostedServerFormState();
}

class _SelfHostedServerFormState extends State<SelfHostedServerForm> {
  final _urlCtrl = TextEditingController();
  final _userCtrl = TextEditingController();
  final _passwordCtrl = TextEditingController();
  final _apiKeyCtrl = TextEditingController();

  bool _testing = false;
  bool _saving = false;
  bool? _testOk;
  String? _testMessage;

  @override
  void dispose() {
    _urlCtrl.dispose();
    _userCtrl.dispose();
    _passwordCtrl.dispose();
    _apiKeyCtrl.dispose();
    super.dispose();
  }

  Map<String, dynamic> _buildPayload() {
    final url = _urlCtrl.text.trim();
    final user = _userCtrl.text.trim();
    final pass = _passwordCtrl.text;
    final key = _apiKeyCtrl.text.trim();
    return <String, dynamic>{
      'base_url': url,
      if (user.isNotEmpty) 'username': user,
      if (pass.isNotEmpty) 'password': pass,
      if (key.isNotEmpty) 'api_key': key,
    };
  }

  String? _validateInputs() {
    final url = _urlCtrl.text.trim();
    if (!url.startsWith('http://') && !url.startsWith('https://')) {
      return '請輸入有效的 http:// 或 https:// 伺服器位址';
    }
    final hasKey = _apiKeyCtrl.text.trim().isNotEmpty;
    final hasUserPass =
        _userCtrl.text.trim().isNotEmpty && _passwordCtrl.text.isNotEmpty;
    if (!hasKey && !hasUserPass) {
      return '請輸入帳號與密碼，或提供 API Key / Token';
    }
    return null;
  }

  Future<void> _handleTest() async {
    final validationErr = _validateInputs();
    if (validationErr != null) {
      setState(() {
        _testOk = false;
        _testMessage = validationErr;
      });
      return;
    }
    setState(() {
      _testing = true;
      _testOk = null;
      _testMessage = null;
    });
    try {
      final res = await widget.onTestConnection(_buildPayload());
      if (!mounted) return;
      final ok = res['ok'] == true;
      final detail = res['detail']?.toString().trim();
      final name = res['server_name']?.toString().trim();
      final ver = res['server_version']?.toString().trim();
      final latency = res['latency_ms'];
      final summary = ok
          ? [
              if (name != null && name.isNotEmpty) name,
              if (ver != null && ver.isNotEmpty) ver,
              if (latency != null) '${latency}ms',
            ].join(' · ')
          : (detail != null && detail.isNotEmpty ? detail : '伺服器連線驗證失敗');
      setState(() {
        _testOk = ok;
        _testMessage = ok
            ? (summary.isNotEmpty ? '連線成功（$summary）' : '連線測試成功')
            : summary;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _testOk = false;
        _testMessage = '連線測試失敗：$e';
      });
    } finally {
      if (mounted) setState(() => _testing = false);
    }
  }

  Future<void> _handleSave() async {
    final validationErr = _validateInputs();
    if (validationErr != null) {
      setState(() {
        _testOk = false;
        _testMessage = validationErr;
      });
      return;
    }
    setState(() => _saving = true);
    try {
      await widget.onSave(_buildPayload());
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  Widget _field({
    required Key key,
    required TextEditingController controller,
    required String label,
    bool obscure = false,
  }) {
    return TextField(
      key: key,
      controller: controller,
      obscureText: obscure,
      style: const TextStyle(color: LuminaTokens.textPrimary, fontSize: 12.5),
      decoration: LuminaSettingsStyles.inputDecoration(
        labelText: label,
        borderRadius: LuminaTokens.radiusSm,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final kind = widget.kind;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _field(
          key: Key('input_${kind}_url'),
          controller: _urlCtrl,
          label: widget.urlHint,
        ),
        const SizedBox(height: LuminaTokens.spaceXs),
        Row(
          children: [
            Expanded(
              child: _field(
                key: Key('input_${kind}_username'),
                controller: _userCtrl,
                label: '使用者名稱（選填）',
              ),
            ),
            const SizedBox(width: LuminaTokens.spaceXs),
            Expanded(
              child: _field(
                key: Key('input_${kind}_password'),
                controller: _passwordCtrl,
                label: '密碼（安全儲存於系統 Keyring）',
                obscure: true,
              ),
            ),
          ],
        ),
        const SizedBox(height: LuminaTokens.spaceXs),
        _field(
          key: Key('input_${kind}_api_key'),
          controller: _apiKeyCtrl,
          label: 'API Key / Access Token（選填，可取代帳號密碼）',
          obscure: true,
        ),
        if (_testMessage != null) ...[
          const SizedBox(height: LuminaTokens.spaceXs),
          Text(
            _testMessage!,
            key: Key('text_test_result_$kind'),
            style: TextStyle(
              color: _testOk == true
                  ? LuminaTokens.statusSuccess
                  : LuminaTokens.statusError,
              fontSize: 12,
              fontWeight: FontWeight.w500,
            ),
          ),
        ],
        const SizedBox(height: LuminaTokens.spaceSm),
        Row(
          mainAxisAlignment: MainAxisAlignment.end,
          children: [
            OutlinedButton(
              key: Key('btn_test_$kind'),
              onPressed: _testing || _saving ? null : _handleTest,
              style: OutlinedButton.styleFrom(
                foregroundColor: LuminaTokens.textSecondary,
                side: BorderSide(color: LuminaTokens.glassCardBorder),
              ),
              child: Text(_testing ? '測試中...' : '測試連線'),
            ),
            const SizedBox(width: LuminaTokens.spaceXs),
            FilledButton(
              key: Key('btn_save_$kind'),
              onPressed: _testing || _saving ? null : _handleSave,
              style: LuminaSettingsStyles.filledButtonStyle(),
              child: Text(_saving ? '儲存中...' : '儲存並連線'),
            ),
          ],
        ),
      ],
    );
  }
}
