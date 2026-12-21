//! Integration tests for `core_providers::process_guard`.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use core_providers::ProviderError;
use core_providers::process_guard::{
    BinaryKind, BinaryLocator, DEFAULT_STDERR_RING_BYTES, ProcessGuard, ProcessSpec,
    is_process_alive,
};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn long_running_spec() -> ProcessSpec {
    #[cfg(target_os = "windows")]
    {
        ProcessSpec::new("cmd").args(["/c", "ping", "-n", "60", "127.0.0.1"])
    }
    #[cfg(unix)]
    {
        ProcessSpec::new("sleep").arg("60")
    }
}

fn heavy_stderr_spec() -> ProcessSpec {
    #[cfg(target_os = "windows")]
    {
        // Writes > 80 KiB to stderr (exceeding standard OS pipe buffers), with clear head/tail markers.
        let script = "echo HEAD_MARKER_0001 1>&2 & for /L %i in (1,1,1500) do @echo LINE_%i_01234567890123456789012345678901234567890123456789 1>&2 & echo TAIL_MARKER_9999 1>&2";
        ProcessSpec::new("cmd").args(["/c", script])
    }
    #[cfg(unix)]
    {
        let script = "echo HEAD_MARKER_0001 >&2; i=1; while [ $i -le 1500 ]; do echo \"LINE_${i}_01234567890123456789012345678901234567890123456789\" >&2; i=$((i+1)); done; echo TAIL_MARKER_9999 >&2";
        ProcessSpec::new("sh").args(["-c", script])
    }
}

async fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_process_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    !is_process_alive(pid)
}

#[tokio::test]
async fn drop_terminates_long_running_process() {
    let spec = long_running_spec();
    let guard = ProcessGuard::spawn(&spec, CancellationToken::new())
        .expect("spawning long-running process should succeed");
    let pid = guard.pid().expect("spawned process must have a PID");

    assert!(
        is_process_alive(pid),
        "spawned process (pid={pid}) should be alive before drop"
    );

    drop(guard);

    assert!(
        wait_until_dead(pid, Duration::from_secs(3)).await,
        "process (pid={pid}) should be terminated shortly after ProcessGuard is dropped"
    );
}

#[tokio::test]
async fn cancellation_token_terminates_process_and_children() {
    let spec = long_running_spec();
    let cancel = CancellationToken::new();
    let guard = ProcessGuard::spawn(&spec, cancel.clone())
        .expect("spawning long-running process should succeed");
    let pid = guard.pid().expect("spawned process must have a PID");

    assert!(
        is_process_alive(pid),
        "spawned process (pid={pid}) should be alive before cancellation"
    );

    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });

    let start = Instant::now();
    let result = guard.wait_with_output().await;
    let elapsed = start.elapsed();

    assert!(
        matches!(result, Err(ProviderError::Cancelled)),
        "expected ProviderError::Cancelled, got: {result:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "cancellation should terminate promptly, took {elapsed:?}"
    );
    assert!(
        wait_until_dead(pid, Duration::from_secs(2)).await,
        "cancelled process (pid={pid}) should not remain alive in OS process table"
    );
}

#[tokio::test]
async fn stderr_ring_buffer_prevents_deadlock_and_keeps_tail() {
    let spec = heavy_stderr_spec().stderr_ring_bytes(DEFAULT_STDERR_RING_BYTES);
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        ProcessGuard::run_capture(&spec, CancellationToken::new()),
    )
    .await
    .expect("heavy stderr process must not deadlock")
    .expect("heavy stderr process should succeed");

    assert_eq!(output.exit_code, Some(0));
    assert!(
        output.stderr.len() <= DEFAULT_STDERR_RING_BYTES,
        "stderr length {} exceeded cap {}",
        output.stderr.len(),
        DEFAULT_STDERR_RING_BYTES
    );
    assert!(
        output.stderr.contains("TAIL_MARKER_9999"),
        "expected tail marker in bounded stderr, got: {}",
        output.stderr
    );
    assert!(
        !output.stderr.contains("HEAD_MARKER_0001"),
        "expected head marker to have been evicted from 4 KiB ring buffer"
    );
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &std::path::Path) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: Only this single integration test mutates `LUMINA_YT_DLP_PATH`.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: Only this single integration test mutates `LUMINA_YT_DLP_PATH`.
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: Restoring previous value on test exit.
        unsafe {
            match &self.previous {
                Some(prev) => std::env::set_var(self.key, prev),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[test]
fn binary_locator_env_override_and_missing_error() {
    let dir = tempdir().expect("create tempdir");
    let fake_explicit = dir.path().join(BinaryKind::YtDlp.executable_name());
    std::fs::write(&fake_explicit, b"stub-explicit").expect("write explicit stub");

    let env_subdir = dir.path().join("env_bin");
    std::fs::create_dir_all(&env_subdir).expect("create env_bin");
    let fake_env = env_subdir.join(BinaryKind::YtDlp.executable_name());
    std::fs::write(&fake_env, b"stub-env").expect("write env stub");

    // 1. Env override resolves when no explicit override is provided.
    {
        let _env = EnvVarGuard::set(BinaryKind::YtDlp.env_var(), &fake_env);
        let locator = BinaryLocator::new().with_system_fallback(false);
        let resolved = locator
            .resolve(BinaryKind::YtDlp)
            .expect("env override should resolve");
        assert_eq!(resolved, fake_env);

        // 2. Explicit override takes precedence over env override.
        let explicit_locator = BinaryLocator::new()
            .with_override(BinaryKind::YtDlp, &fake_explicit)
            .with_system_fallback(false);
        let resolved_explicit = explicit_locator
            .resolve(BinaryKind::YtDlp)
            .expect("explicit override should take precedence");
        assert_eq!(resolved_explicit, fake_explicit);
    }

    // 3. Missing binary returns ProviderError::BinaryMissing with searched locations.
    {
        let _env = EnvVarGuard::remove(BinaryKind::YtDlp.env_var());
        let missing_override = dir.path().join("does-not-exist-yt-dlp");
        let locator = BinaryLocator::new()
            .with_override(BinaryKind::YtDlp, &missing_override)
            .with_system_fallback(false);

        let err = locator
            .resolve(BinaryKind::YtDlp)
            .expect_err("missing binary must error");
        match err {
            ProviderError::BinaryMissing { binary, searched } => {
                assert_eq!(binary, "yt-dlp");
                assert!(
                    searched.iter().any(|s| s.contains("does-not-exist-yt-dlp")),
                    "searched paths should list checked override: {searched:?}"
                );
            }
            other => panic!("expected BinaryMissing, got: {other:?}"),
        }

        // Also test full 4-step search path (including user dir, bundled dir, PATH) for a
        // guaranteed-nonexistent custom binary name.
        let full_err = BinaryLocator::new()
            .resolve_custom("lumina-nonexistent-binary-9f8e7d", None)
            .expect_err("nonexistent binary should fail full search");
        match full_err {
            ProviderError::BinaryMissing { binary, searched } => {
                assert_eq!(binary, "lumina-nonexistent-binary-9f8e7d");
                assert!(
                    searched.iter().any(|s| s.contains("PATH")),
                    "full search should include PATH fallback: {searched:?}"
                );
            }
            other => panic!("expected BinaryMissing, got: {other:?}"),
        }
    }
}

#[test]
fn binary_locator_resolves_nested_python_zipapp_and_quickjs() {
    let dir = tempdir().expect("create tempdir");
    let py_dir = dir.path().join("python");
    std::fs::create_dir_all(&py_dir).expect("create python subdir");

    let py_exe = py_dir.join(BinaryKind::Python.executable_name());
    let pyz = dir.path().join(BinaryKind::YtDlpZipapp.executable_name());
    let qjs = dir.path().join(BinaryKind::QuickJs.executable_name());
    std::fs::write(&py_exe, b"stub-py").unwrap();
    std::fs::write(&pyz, b"stub-pyz").unwrap();
    std::fs::write(&qjs, b"stub-qjs").unwrap();

    let locator = BinaryLocator::new()
        .with_extra_dir(dir.path())
        .with_system_fallback(false);

    assert_eq!(locator.resolve(BinaryKind::Python).unwrap(), py_exe);
    assert_eq!(locator.resolve(BinaryKind::YtDlpZipapp).unwrap(), pyz);
    assert_eq!(locator.resolve(BinaryKind::QuickJs).unwrap(), qjs);

    let override_locator = BinaryLocator::new()
        .with_override(BinaryKind::Python, &py_exe)
        .with_override(BinaryKind::YtDlpZipapp, &pyz)
        .with_override(BinaryKind::QuickJs, &qjs)
        .with_system_fallback(false);

    assert_eq!(
        override_locator.resolve(BinaryKind::Python).unwrap(),
        py_exe
    );
    assert_eq!(
        override_locator.resolve(BinaryKind::YtDlpZipapp).unwrap(),
        pyz
    );
    assert_eq!(override_locator.resolve(BinaryKind::QuickJs).unwrap(), qjs);
}
