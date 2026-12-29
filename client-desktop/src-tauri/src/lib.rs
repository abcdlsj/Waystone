//! Tauri v2 command layer for Waystone Desktop (macOS & Windows).

mod account;
mod config;
mod controller;
mod keymap;
mod signal;

use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Manager, State};
use tokio::sync::oneshot;

use waystone_proto::device::{DeviceId, VideoCodec};
use waystone_proto::input::{InputEvent, MouseButton};
use waystone_proto::signal::SessionControl;

use crate::config::SavedForwardRule;
use crate::controller::{AppSnapshot, ControllerCmd, ControllerHandle};

#[tauri::command]
fn get_snapshot(state: State<'_, ControllerHandle>) -> AppSnapshot {
    state.snapshot()
}

#[tauri::command]
async fn pair_device(
    state: State<'_, ControllerHandle>,
    uri: String,
    name: Option<String>,
) -> Result<AppSnapshot, String> {
    state.pair(&uri, name).await.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn unpair_device(state: State<'_, ControllerHandle>) -> Result<AppSnapshot, String> {
    state.unpair().map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn reconnect_pool(state: State<'_, ControllerHandle>) {
    let _ = state.tx.send(ControllerCmd::Reload);
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
fn connect_host(
    state: State<'_, ControllerHandle>,
    target_id: String,
    headless: bool,
    codec: String,
    width: u32,
    height: u32,
    fps: u32,
    audio: bool,
    video_channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    let codec = match codec.as_str() {
        "h265" | "hevc" => VideoCodec::H265,
        _ => VideoCodec::H264,
    };
    state
        .tx
        .send(ControllerCmd::StartSession {
            target: DeviceId::new(target_id),
            headless,
            codec,
            width,
            height,
            fps,
            audio,
            video_channel,
        })
        .map_err(|_| "controller task is not running".to_string())
}

#[tauri::command]
fn disconnect_session(state: State<'_, ControllerHandle>, lock_screen: bool) {
    let _ = state.tx.send(ControllerCmd::Disconnect { lock_screen });
}

#[tauri::command]
fn request_keyframe(state: State<'_, ControllerHandle>) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::RequestKeyframe));
}

#[tauri::command]
fn set_frame_rate(state: State<'_, ControllerHandle>, fps: u32) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::SetFrameRate {
            fps,
        }));
}

#[tauri::command]
fn set_resolution(state: State<'_, ControllerHandle>, width: u32, height: u32) {
    let _ = state
        .tx
        .send(ControllerCmd::SendControl(SessionControl::SetResolution {
            width,
            height,
        }));
}

#[tauri::command]
fn set_audio_enabled(state: State<'_, ControllerHandle>, enabled: bool) {
    let _ = state.tx.send(ControllerCmd::SendControl(
        SessionControl::SetAudioEnabled { enabled },
    ));
}

#[tauri::command]
async fn add_port_forward(
    state: State<'_, ControllerHandle>,
    local_port: u16,
    remote_port: u16,
) -> Result<u16, String> {
    let (tx, rx) = oneshot::channel();
    state
        .tx
        .send(ControllerCmd::AddForward {
            local_port,
            remote_port,
            reply: tx,
        })
        .map_err(|_| "controller task is not running".to_string())?;
    rx.await
        .map_err(|_| "session ended".to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn remove_port_forward(state: State<'_, ControllerHandle>, local_port: u16) {
    let _ = state.tx.send(ControllerCmd::RemoveForward { local_port });
}

#[tauri::command]
fn save_forward_rules(
    state: State<'_, ControllerHandle>,
    peer_id: String,
    rules: Vec<SavedForwardRule>,
) -> Result<AppSnapshot, String> {
    state
        .save_forward_rules(&peer_id, rules)
        .map_err(|e| format!("{e:#}"))
}

// MARK: Low-latency input commands (bypass pool loop)

fn push_input(state: &State<'_, ControllerHandle>, reliable: bool, event: InputEvent) {
    let guard = state
        .active_engine
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(engine) = guard.as_ref() {
        let mut buf = Vec::with_capacity(16);
        event.encode(&mut buf);
        engine.send_input(reliable, buf);
    }
}

#[tauri::command]
fn send_mouse_move(state: State<'_, ControllerHandle>, x: f64, y: f64) {
    let nx = (x.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    let ny = (y.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    push_input(&state, false, InputEvent::MouseMove { x: nx, y: ny });
}

#[tauri::command]
fn send_mouse_move_rel(state: State<'_, ControllerHandle>, dx: i16, dy: i16) {
    if dx == 0 && dy == 0 {
        return;
    }
    push_input(&state, false, InputEvent::MouseMoveRel { dx, dy });
}

#[tauri::command]
fn send_text(state: State<'_, ControllerHandle>, text: String) {
    if text.is_empty() {
        return;
    }
    push_input(&state, true, InputEvent::Text(text));
}

#[tauri::command]
fn send_mouse_button(state: State<'_, ControllerHandle>, button: u8, down: bool, x: f64, y: f64) {
    let Some(button) = MouseButton::from_u8(button) else {
        return;
    };
    let nx = (x.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    let ny = (y.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    push_input(
        &state,
        true,
        InputEvent::MouseButton {
            button,
            down,
            x: nx,
            y: ny,
        },
    );
}

#[tauri::command]
fn send_mouse_wheel(state: State<'_, ControllerHandle>, dx: i16, dy: i16) {
    push_input(&state, true, InputEvent::MouseWheel { dx, dy });
}

#[tauri::command]
fn send_key(state: State<'_, ControllerHandle>, code: String, down: bool, modifiers: u8) {
    if let Some(hid) = keymap::dom_code_to_hid(&code) {
        push_input(
            &state,
            true,
            InputEvent::Key {
                code: hid,
                down,
                modifiers,
            },
        );
    }
}

#[tauri::command]
fn release_all_input(state: State<'_, ControllerHandle>) {
    push_input(&state, true, InputEvent::ReleaseAll);
}

#[tauri::command]
fn set_video_bitrate(state: State<'_, ControllerHandle>, bitrate_bps: u32) {
    if bitrate_bps > 0 {
        if let Some(engine) = state
            .active_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            engine.set_video_bitrate(bitrate_bps);
        }
    }
}

#[tauri::command]
fn get_stream_prefs(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> crate::account::StreamPreferences {
    account.stream_prefs()
}

#[tauri::command]
fn save_stream_prefs(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    prefs: crate::account::StreamPreferences,
) -> Result<crate::account::StreamPreferences, String> {
    account.save_stream_prefs(prefs).map_err(|e| e.to_string())
}

#[tauri::command]
fn account_status(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> id_client::AccountStatus {
    account.status()
}

#[tauri::command]
async fn account_connect(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    server_url: String,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.connect_server(&server_url))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_disconnect(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.disconnect_server())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_deep_link(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    raw_url: String,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.handle_deep_link(&raw_url))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_browser_sign_in(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<String, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.start_browser_sign_in())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_device_start(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::PendingDeviceFlow, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.start_device_sign_in())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn account_device_cancel(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::AccountStatus, String> {
    account.cancel_device_sign_in().map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_recovery_login(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    handle: String,
    recovery_key: String,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.login_with_recovery_key(&handle, &recovery_key))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_unlock(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    recovery_key: String,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.unlock_vault_with_recovery_key(&recovery_key))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_refresh(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.refresh_status())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_sync(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.sync_now())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_sign_out(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.sign_out())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn account_set_paused(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    paused: bool,
) -> Result<id_client::AccountStatus, String> {
    account.set_sync_paused(paused).map_err(|e| e.to_string())
}

#[tauri::command]
fn account_set_include_secrets(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    include: bool,
) -> Result<id_client::AccountStatus, String> {
    account
        .set_include_secrets(include)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn account_revoke_session(
    account: State<'_, std::sync::Arc<crate::account::WaystoneAccountService>>,
    session_id: String,
) -> Result<id_client::AccountStatus, String> {
    let svc = account.inner().clone();
    tokio::task::spawn_blocking(move || svc.revoke_session(&session_id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "waystone_desktop_lib=info,waystone_rtc=warn".into()),
        )
        .try_init();

    tauri::Builder::default()
        .setup(|app| {
            let app_handle = app.handle().clone();
            let account = crate::account::WaystoneAccountService::start(crate::config::state_dir())
                .map_err(|e| std::io::Error::other(e.to_string()))?;

            let status_app = app_handle.clone();
            account.add_status_listener(move |status| {
                let _ = tauri::Emitter::emit(&status_app, "waystone:account-status", status);
            });

            let handle = ControllerHandle::start(app_handle.clone(), Some(account.clone()));

            let tx = handle.tx.clone();
            let prefs_app = app_handle.clone();
            let prefs_account = account.clone();
            account.set_on_remote_applied(std::sync::Arc::new(
                move |cfg_changed, prefs_changed| {
                    if cfg_changed {
                        let _ = tx.send(ControllerCmd::Reload);
                    }
                    if prefs_changed {
                        let _ = tauri::Emitter::emit(
                            &prefs_app,
                            "waystone:stream-prefs",
                            prefs_account.stream_prefs(),
                        );
                    }
                },
            ));

            for arg in std::env::args().skip(1) {
                if arg.starts_with("waystone://account/connect") {
                    let _ = account.handle_deep_link(&arg);
                }
            }

            app.manage(account);
            app.manage(handle);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            pair_device,
            unpair_device,
            reconnect_pool,
            connect_host,
            disconnect_session,
            request_keyframe,
            set_frame_rate,
            set_resolution,
            set_audio_enabled,
            add_port_forward,
            remove_port_forward,
            save_forward_rules,
            send_mouse_move,
            send_mouse_move_rel,
            send_mouse_button,
            send_mouse_wheel,
            send_key,
            send_text,
            release_all_input,
            set_video_bitrate,
            get_stream_prefs,
            save_stream_prefs,
            account_status,
            account_connect,
            account_disconnect,
            account_deep_link,
            account_browser_sign_in,
            account_device_start,
            account_device_cancel,
            account_recovery_login,
            account_unlock,
            account_refresh,
            account_sync,
            account_sign_out,
            account_set_paused,
            account_set_include_secrets,
            account_revoke_session,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Waystone desktop")
        .run(|app, event| {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let tauri::RunEvent::Opened { urls } = event {
                use tauri::Manager;
                if let Some(account) =
                    app.try_state::<std::sync::Arc<crate::account::WaystoneAccountService>>()
                {
                    for url in urls {
                        if url.as_str().starts_with("waystone://account/connect") {
                            let _ = account.handle_deep_link(url.as_str());
                        }
                    }
                }
            }
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            let _ = (app, event);
        });
}
