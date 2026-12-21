use core_ffi::ipc::cli::execute_cli_args;
use core_ffi::ipc::protocol::{IpcCommand, IpcRequest, IpcResponse, SOCKET_ENV_VAR};
use core_ffi::ipc::transport::{
    IpcClientError, IpcClientOptions, IpcHandler, IpcServerHandle, send_request_async,
};
use core_ffi::{
    lumina_init_headless, lumina_ipc_complete_request, lumina_ipc_default_socket_name,
    lumina_ipc_forward_cli_args, lumina_ipc_server_start, lumina_ipc_server_stop,
    lumina_ipc_set_request_callback, lumina_playback_play, lumina_shutdown, lumina_string_free,
};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use uuid::Uuid;

static GLOBAL_IPC_TEST_LOCK: Mutex<()> = Mutex::new(());
static CALLBACK_RECORDER: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn recorded_callbacks() -> &'static Mutex<Vec<String>> {
    CALLBACK_RECORDER.get_or_init(|| Mutex::new(Vec::new()))
}

fn unique_socket_name(prefix: &str) -> String {
    format!("{prefix}-{}.sock", Uuid::new_v4())
}

extern "C" fn test_ipc_callback(request_id: u64, request_json: *mut c_char) {
    let raw = if request_json.is_null() {
        String::new()
    } else {
        let s = unsafe { CStr::from_ptr(request_json) }
            .to_string_lossy()
            .into_owned();
        unsafe { lumina_string_free(request_json) };
        s
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    let cmd_type = parsed["command_type"].as_str().unwrap_or("unknown");
    recorded_callbacks()
        .lock()
        .unwrap()
        .push(cmd_type.to_string());

    let resp = serde_json::json!({
        "ok": true,
        "command": cmd_type,
        "message": format!("dart-handled:{cmd_type}"),
        "data": { "handled_by": "test_callback", "request_id": request_id }
    });
    let c_resp = CString::new(resp.to_string()).unwrap();
    let _ = lumina_ipc_complete_request(request_id, c_resp.as_ptr());
}

#[tokio::test]
async fn socket_roundtrip_all_commands_and_concurrent_clients() {
    let sock = unique_socket_name("lumina-roundtrip");
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_cb = Arc::clone(&seen);

    let handler: IpcHandler = Arc::new(move |req: IpcRequest| {
        let seen_cb = Arc::clone(&seen_cb);
        Box::pin(async move {
            let name = req.command.name().to_string();
            seen_cb.lock().unwrap().push(name.clone());
            match req.command {
                IpcCommand::Current => IpcResponse::ok(
                    "current",
                    None,
                    Some(serde_json::json!({
                        "status": "playing",
                        "position_ms": 12000,
                        "duration_ms": 180000,
                        "volume_percent": 75,
                        "is_muted": false,
                        "repeat_mode": "off",
                        "shuffle": false,
                        "queue_index": 0,
                        "queue_length": 1,
                        "track": { "id": "t1", "title": "Song", "artist": "Artist", "album": "Alb", "duration_ms": 180000 }
                    })),
                ),
                IpcCommand::Queue => IpcResponse::ok(
                    "queue",
                    None,
                    Some(serde_json::json!({
                        "current_index": 0,
                        "total": 1,
                        "repeat_mode": "off",
                        "shuffle": false,
                        "items": []
                    })),
                ),
                other => IpcResponse::ok(other.name(), Some(format!("ok:{}", other.name())), None),
            }
        })
    });

    let mut server = IpcServerHandle::start(sock.clone(), handler).expect("start server");
    let opts = IpcClientOptions {
        socket_name: sock,
        connect_timeout: Duration::from_millis(800),
        response_timeout: Duration::from_millis(1500),
        retry_if_missing: false,
    };

    let mut set = tokio::task::JoinSet::new();
    for i in 0..6 {
        let o = opts.clone();
        set.spawn(async move {
            let cmd = match i % 3 {
                0 => IpcCommand::Toggle,
                1 => IpcCommand::Current,
                _ => IpcCommand::Queue,
            };
            send_request_async(&IpcRequest::new(cmd), &o).await
        });
    }
    while let Some(res) = set.join_next().await {
        let resp = res.expect("join ok").expect("roundtrip ok");
        assert!(resp.ok);
    }
    assert_eq!(seen.lock().unwrap().len(), 6);
    server.stop();
}

#[tokio::test]
async fn socket_fast_fails_when_server_missing_and_times_out_when_stalled() {
    let missing = unique_socket_name("lumina-missing");
    let opts = IpcClientOptions {
        socket_name: missing,
        connect_timeout: Duration::from_millis(300),
        response_timeout: Duration::from_millis(300),
        retry_if_missing: false,
    };
    let err = send_request_async(&IpcRequest::new(IpcCommand::Current), &opts)
        .await
        .expect_err("expected missing error");
    assert!(matches!(err, IpcClientError::NotRunning(_)));

    let slow_sock = unique_socket_name("lumina-slow");
    let slow_handler: IpcHandler = Arc::new(|_req| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            IpcResponse::ok("current", None, None)
        })
    });
    let mut server = IpcServerHandle::start(slow_sock.clone(), slow_handler).unwrap();
    let slow_opts = IpcClientOptions {
        socket_name: slow_sock,
        connect_timeout: Duration::from_millis(500),
        response_timeout: Duration::from_millis(100),
        retry_if_missing: false,
    };
    let err2 = send_request_async(&IpcRequest::new(IpcCommand::Current), &slow_opts)
        .await
        .expect_err("expected timeout");
    assert!(matches!(err2, IpcClientError::ResponseTimeout(_)));
    server.stop();
}

#[test]
fn c_abi_server_fallback_callback_and_cli_binary_end_to_end() {
    let _guard = GLOBAL_IPC_TEST_LOCK.lock().unwrap();
    assert_eq!(lumina_init_headless(), 0);
    let track_json = CString::new(r#"{"id":"demo-1","title":"Demo Track","artist":"Lumina","album":"Test","duration_ms":200000}"#).unwrap();
    assert_eq!(lumina_playback_play(track_json.as_ptr()), 0);

    let default_ptr = lumina_ipc_default_socket_name();
    assert!(!default_ptr.is_null());
    let default_name = unsafe { CStr::from_ptr(default_ptr) }
        .to_string_lossy()
        .into_owned();
    assert!(default_name.contains("debug"));
    unsafe { lumina_string_free(default_ptr) };

    let sock = unique_socket_name("lumina-cabi");
    let c_sock = CString::new(sock.as_str()).unwrap();
    assert_eq!(lumina_ipc_set_request_callback(None), 0);
    assert_eq!(lumina_ipc_server_start(c_sock.as_ptr()), 0);

    // 1. Headless fallback via lumina_ipc_forward_cli_args (volume + current --json)
    let args_vol =
        CString::new(serde_json::json!(["--socket", &sock, "volume", "60"]).to_string()).unwrap();
    let mut exit_code = -1;
    let mut should_focus = -1;
    let mut out_stdout: *mut c_char = std::ptr::null_mut();
    let mut out_stderr: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        lumina_ipc_forward_cli_args(
            args_vol.as_ptr(),
            2000,
            0,
            &mut exit_code,
            &mut should_focus,
            &mut out_stdout,
            &mut out_stderr,
        ),
        0
    );
    assert_eq!(exit_code, 0);
    assert_eq!(should_focus, 0);
    if !out_stdout.is_null() {
        let txt = unsafe { CStr::from_ptr(out_stdout) }
            .to_string_lossy()
            .into_owned();
        assert!(txt.contains("Volume: 60%"));
        unsafe { lumina_string_free(out_stdout) };
    }
    if !out_stderr.is_null() {
        unsafe { lumina_string_free(out_stderr) };
    }

    // 2. Real lumina binary subprocess against the live Local Socket using env override
    let exe = env!("CARGO_BIN_EXE_lumina");
    let output = Command::new(exe)
        .env(SOCKET_ENV_VAR, &sock)
        .args(["current", "--json"])
        .output()
        .expect("spawn lumina cli binary");
    assert!(
        output.status.success(),
        "cli failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout_str = String::from_utf8(output.stdout).unwrap();
    let cur_json: serde_json::Value = serde_json::from_str(stdout_str.trim()).unwrap();
    assert_eq!(cur_json["ok"], true);
    assert_eq!(cur_json["command"], "current");
    assert_eq!(cur_json["data"]["volume_percent"], 60);

    // 3. Callback bridge roundtrip + empty args wakeup focus flag
    recorded_callbacks().lock().unwrap().clear();
    assert_eq!(lumina_ipc_set_request_callback(Some(test_ipc_callback)), 0);
    let cli_res = execute_cli_args(
        &["--socket".into(), sock, "toggle".into(), "--json".into()],
        None,
        2000,
        false,
    );
    assert_eq!(cli_res.exit_code, 0);
    assert!(!cli_res.should_focus);
    let cb_json: serde_json::Value = serde_json::from_str(cli_res.stdout.trim()).unwrap();
    assert_eq!(cb_json["data"]["handled_by"], "test_callback");
    assert_eq!(recorded_callbacks().lock().unwrap().as_slice(), ["toggle"]);

    // 4. Empty args -> wakeup sets should_focus = 1
    let wakeup_args = CString::new("[]").unwrap();
    let mut w_exit = -1;
    let mut w_focus = -1;
    let mut w_out: *mut c_char = std::ptr::null_mut();
    let mut w_err: *mut c_char = std::ptr::null_mut();
    unsafe { std::env::set_var(SOCKET_ENV_VAR, c_sock.to_str().unwrap()) };
    let rc = lumina_ipc_forward_cli_args(
        wakeup_args.as_ptr(),
        2000,
        0,
        &mut w_exit,
        &mut w_focus,
        &mut w_out,
        &mut w_err,
    );
    unsafe { std::env::remove_var(SOCKET_ENV_VAR) };
    assert_eq!(rc, 0);
    assert_eq!(w_exit, 0);
    assert_eq!(w_focus, 1);
    if !w_out.is_null() {
        unsafe { lumina_string_free(w_out) };
    }
    if !w_err.is_null() {
        unsafe { lumina_string_free(w_err) };
    }

    assert_eq!(lumina_ipc_set_request_callback(None), 0);
    assert_eq!(lumina_ipc_server_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
}
