use std::time::Duration;

use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition};

use super::types::{MediaPlaybackKind, NormalizedMetadata};

pub(crate) trait OsMediaBackend: Send {
    fn set_metadata(&mut self, meta: &NormalizedMetadata) -> Result<(), String>;
    fn set_playback(
        &mut self,
        kind: MediaPlaybackKind,
        position_ms: Option<u64>,
    ) -> Result<(), String>;
    fn shutdown(&mut self);
}

fn to_souvlaki_playback(kind: MediaPlaybackKind, position_ms: Option<u64>) -> MediaPlayback {
    let progress = position_ms.map(|ms| MediaPosition(Duration::from_millis(ms)));
    match kind {
        MediaPlaybackKind::Stopped => MediaPlayback::Stopped,
        MediaPlaybackKind::Paused => MediaPlayback::Paused { progress },
        MediaPlaybackKind::Playing => MediaPlayback::Playing { progress },
    }
}

fn push_metadata_to_controls(
    controls: &mut MediaControls,
    meta: &NormalizedMetadata,
) -> Result<(), String> {
    let duration = meta.duration_ms.map(Duration::from_millis);
    let full = MediaMetadata {
        title: meta.title.as_deref(),
        artist: meta.artist.as_deref(),
        album: meta.album.as_deref(),
        cover_url: meta.cover_url.as_deref(),
        duration,
    };
    match controls.set_metadata(full) {
        Ok(()) => Ok(()),
        Err(first_err) if meta.cover_url.is_some() => {
            tracing::warn!(
                error = %first_err,
                "SMTC/OS cover_url rejected; retrying metadata without cover_url"
            );
            let fallback = MediaMetadata {
                title: meta.title.as_deref(),
                artist: meta.artist.as_deref(),
                album: meta.album.as_deref(),
                cover_url: None,
                duration,
            };
            controls
                .set_metadata(fallback)
                .map_err(|e| format!("set_metadata failed: {e}"))
        }
        Err(err) => Err(format!("set_metadata failed: {err}")),
    }
}

#[cfg(target_os = "windows")]
mod platform_impl {
    use super::*;
    use souvlaki::PlatformConfig;
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use windows::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
        PostMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    const WM_WAKE_MEDIA_WORKER: u32 = WM_APP + 41;

    unsafe extern "system" fn smtc_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    enum WorkerCmd {
        SetMetadata {
            meta: NormalizedMetadata,
            reply: mpsc::SyncSender<Result<(), String>>,
        },
        SetPlayback {
            kind: MediaPlaybackKind,
            pos_ms: Option<u64>,
            reply: mpsc::SyncSender<Result<(), String>>,
        },
        Shutdown,
    }

    pub(crate) struct SouvlakiBackend {
        hwnd_raw: usize,
        queue: Arc<Mutex<VecDeque<WorkerCmd>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl SouvlakiBackend {
        pub(crate) fn new(
            on_event: impl Fn(MediaControlEvent) + Send + Sync + 'static,
        ) -> Result<Self, String> {
            let queue = Arc::new(Mutex::new(VecDeque::<WorkerCmd>::new()));
            let queue_worker = Arc::clone(&queue);
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<usize, String>>(1);

            let handle = thread::Builder::new()
                .name("lumina-smtc".to_string())
                .spawn(move || {
                    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                    let com_initialized = com_hr.is_ok();

                    let hmodule = match unsafe { GetModuleHandleW(None) } {
                        Ok(m) => m,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("GetModuleHandleW failed: {e}")));
                            if com_initialized {
                                unsafe { CoUninitialize() };
                            }
                            return;
                        }
                    };

                    let class_name = w!("LUMINA_AUDIO_SMTC_HOST");
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(smtc_wnd_proc),
                        hInstance: hmodule.into(),
                        lpszClassName: class_name,
                        ..Default::default()
                    };
                    let atom = unsafe { RegisterClassW(&wc) };
                    if atom == 0 {
                        let err = unsafe { GetLastError() };
                        if err != ERROR_CLASS_ALREADY_EXISTS {
                            let _ = ready_tx.send(Err(format!("RegisterClassW failed: {err:?}")));
                            if com_initialized {
                                unsafe { CoUninitialize() };
                            }
                            return;
                        }
                    }

                    // Hidden top-level WS_OVERLAPPEDWINDOW (NOT HWND_MESSAGE) is required for WinRT
                    // ISystemMediaTransportControlsInterop::GetForWindow and persists across tray hide.
                    let hwnd = match unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            class_name,
                            w!("Lumina Audio"),
                            WS_OVERLAPPEDWINDOW,
                            0,
                            0,
                            0,
                            0,
                            None,
                            None,
                            Some(hmodule.into()),
                            None,
                        )
                    } {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {e}")));
                            if com_initialized {
                                unsafe { CoUninitialize() };
                            }
                            return;
                        }
                    };

                    let config = PlatformConfig {
                        display_name: "Lumina Audio",
                        dbus_name: "lumina_audio",
                        hwnd: Some(hwnd.0),
                    };
                    let mut controls = match MediaControls::new(config) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = unsafe { DestroyWindow(hwnd) };
                            if com_initialized {
                                unsafe { CoUninitialize() };
                            }
                            let _ = ready_tx.send(Err(format!("MediaControls::new failed: {e}")));
                            return;
                        }
                    };

                    if let Err(e) = controls.attach(on_event) {
                        drop(controls);
                        let _ = unsafe { DestroyWindow(hwnd) };
                        if com_initialized {
                            unsafe { CoUninitialize() };
                        }
                        let _ = ready_tx.send(Err(format!("MediaControls::attach failed: {e}")));
                        return;
                    }

                    let _ = ready_tx.send(Ok(hwnd.0 as usize));

                    let mut msg = MSG::default();
                    loop {
                        let res = unsafe { GetMessageW(&mut msg, Some(hwnd), 0, 0) };
                        if res.0 <= 0 {
                            break;
                        }
                        if msg.message == WM_WAKE_MEDIA_WORKER {
                            let mut should_exit = false;
                            loop {
                                let cmd = {
                                    let mut guard =
                                        queue_worker.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.pop_front()
                                };
                                let Some(cmd) = cmd else {
                                    break;
                                };
                                match cmd {
                                    WorkerCmd::SetMetadata { meta, reply } => {
                                        let _ = reply
                                            .send(push_metadata_to_controls(&mut controls, &meta));
                                    }
                                    WorkerCmd::SetPlayback {
                                        kind,
                                        pos_ms,
                                        reply,
                                    } => {
                                        let pb = to_souvlaki_playback(kind, pos_ms);
                                        let r = controls
                                            .set_playback(pb)
                                            .map_err(|e| format!("set_playback failed: {e}"));
                                        let _ = reply.send(r);
                                    }
                                    WorkerCmd::Shutdown => {
                                        should_exit = true;
                                        break;
                                    }
                                }
                            }
                            if should_exit {
                                break;
                            }
                        } else {
                            let _ = unsafe { TranslateMessage(&msg) };
                            unsafe { DispatchMessageW(&msg) };
                        }
                    }

                    let _ = controls.set_playback(MediaPlayback::Stopped);
                    drop(controls);
                    let _ = unsafe { DestroyWindow(hwnd) };
                    if com_initialized {
                        unsafe { CoUninitialize() };
                    }
                })
                .map_err(|e| format!("spawn lumina-smtc thread failed: {e}"))?;

            let hwnd_raw = ready_rx
                .recv()
                .map_err(|_| "lumina-smtc thread exited before ready".to_string())??;

            Ok(Self {
                hwnd_raw,
                queue,
                thread: Some(handle),
            })
        }

        fn send_cmd(&self, cmd: WorkerCmd) -> Result<(), String> {
            {
                let mut guard = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                guard.push_back(cmd);
            }
            let hwnd = HWND(self.hwnd_raw as *mut c_void);
            unsafe { PostMessageW(Some(hwnd), WM_WAKE_MEDIA_WORKER, WPARAM(0), LPARAM(0)) }
                .map_err(|e| format!("PostMessageW failed: {e}"))?;
            Ok(())
        }
    }

    impl OsMediaBackend for SouvlakiBackend {
        fn set_metadata(&mut self, meta: &NormalizedMetadata) -> Result<(), String> {
            if self.thread.is_none() {
                return Err("media controls backend shut down".to_string());
            }
            let (tx, rx) = mpsc::sync_channel(1);
            self.send_cmd(WorkerCmd::SetMetadata {
                meta: meta.clone(),
                reply: tx,
            })?;
            rx.recv()
                .map_err(|_| "lumina-smtc worker terminated".to_string())?
        }

        fn set_playback(
            &mut self,
            kind: MediaPlaybackKind,
            position_ms: Option<u64>,
        ) -> Result<(), String> {
            if self.thread.is_none() {
                return Err("media controls backend shut down".to_string());
            }
            let (tx, rx) = mpsc::sync_channel(1);
            self.send_cmd(WorkerCmd::SetPlayback {
                kind,
                pos_ms: position_ms,
                reply: tx,
            })?;
            rx.recv()
                .map_err(|_| "lumina-smtc worker terminated".to_string())?
        }

        fn shutdown(&mut self) {
            if let Some(handle) = self.thread.take() {
                let _ = self.send_cmd(WorkerCmd::Shutdown);
                let _ = handle.join();
            }
        }
    }

    impl Drop for SouvlakiBackend {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform_impl {
    use super::*;
    use souvlaki::PlatformConfig;

    pub(crate) struct SouvlakiBackend {
        controls: Option<MediaControls>,
    }

    impl SouvlakiBackend {
        pub(crate) fn new(
            on_event: impl Fn(MediaControlEvent) + Send + Sync + 'static,
        ) -> Result<Self, String> {
            let config = PlatformConfig {
                display_name: "Lumina Audio",
                dbus_name: "lumina_audio",
                hwnd: None,
            };
            let mut controls = MediaControls::new(config)
                .map_err(|e| format!("MediaControls::new failed: {e}"))?;
            controls
                .attach(on_event)
                .map_err(|e| format!("MediaControls::attach failed: {e}"))?;
            Ok(Self {
                controls: Some(controls),
            })
        }
    }

    impl OsMediaBackend for SouvlakiBackend {
        fn set_metadata(&mut self, meta: &NormalizedMetadata) -> Result<(), String> {
            let controls = self
                .controls
                .as_mut()
                .ok_or_else(|| "media controls backend shut down".to_string())?;
            push_metadata_to_controls(controls, meta)
        }

        fn set_playback(
            &mut self,
            kind: MediaPlaybackKind,
            position_ms: Option<u64>,
        ) -> Result<(), String> {
            let controls = self
                .controls
                .as_mut()
                .ok_or_else(|| "media controls backend shut down".to_string())?;
            controls
                .set_playback(to_souvlaki_playback(kind, position_ms))
                .map_err(|e| format!("set_playback failed: {e}"))
        }

        fn shutdown(&mut self) {
            if let Some(mut controls) = self.controls.take() {
                let _ = controls.set_playback(MediaPlayback::Stopped);
                drop(controls);
            }
        }
    }

    impl Drop for SouvlakiBackend {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

pub(crate) use platform_impl::SouvlakiBackend;
