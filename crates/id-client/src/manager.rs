use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use url::Url;
use zeroize::Zeroize;

use crate::client::{DevicePollOutcome, IdHttpClient};
use crate::crypto::{
    b64url_decode, b64url_encode, canonical_json_bytes, decrypt_config_payload,
    derive_recovery_auth_verifier, derive_recovery_wrap_key, encrypt_config_payload, generate_pkce,
    parse_recovery_key, passkey_prf_wrap_aad, random_token, sha256_b64u, unwrap_mvk_packed,
    EphemeralEcdhKeypair, RECOVERY_WRAP_AAD,
};
use crate::error::{IdError, Result};
use crate::html::callback_html;
use crate::secret::{HybridSecretStore, SecretStore};
use crate::types::{
    AccountMeta, AccountStatus, PendingDeviceFlow, PendingExternalOAuth, SealedVaultKey,
    SessionInfo, Snapshot, SyncAdapter, TokenBundle,
};
use crate::url::{normalize_server_url, parse_connect_deep_link, resolve_default_server_url};

const SECRET_ACCESS_TOKEN: &str = "access_token";
const SECRET_REFRESH_TOKEN: &str = "refresh_token";
const SECRET_MVK: &str = "mvk";
const MAX_CONFLICT_RETRIES: usize = 3;
const DEFAULT_DEBOUNCE_MS: u64 = 2_500;

/// Configuration for initializing an `IdManager` instance.
#[derive(Debug, Clone)]
pub struct ManagerConfig {
    pub app_id: String,
    pub app_title: String,
    pub namespace: String,
    pub data_dir: PathBuf,
    pub meta_path: PathBuf,
    pub device_name: String,
    pub default_server_url: Option<String>,
    pub debounce_ms: u64,
}

impl ManagerConfig {
    pub fn new(app_id: impl Into<String>, app_title: impl Into<String>, data_dir: PathBuf) -> Self {
        let app_id = app_id.into();
        let meta_path = data_dir.join("id-account.json");
        Self {
            app_id,
            app_title: app_title.into(),
            namespace: "default".to_string(),
            data_dir,
            meta_path,
            device_name: default_device_name(),
            default_server_url: None,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
        }
    }
}

pub type StatusListener = Arc<dyn Fn(AccountStatus) + Send + Sync>;

struct InnerState {
    meta: AccountMeta,
    access_token: String,
    refresh_token: String,
    mvk: Option<[u8; 32]>,
    vault_initialized: bool,
    syncing: bool,
    sessions: Vec<SessionInfo>,
    secrets_loaded: bool,
}

struct DebounceState {
    armed: bool,
    generation: u64,
}

struct SecondaryNamespace {
    app_id: String,
    namespace: String,
    adapter: Arc<dyn SyncAdapter>,
}

struct PendingExternalOAuthState {
    server_url: String,
    client_id: String,
    redirect_uri: String,
    state: String,
    code_verifier: String,
    code_challenge: String,
    device_name: String,
    platform: String,
    ecdh_keypair: EphemeralEcdhKeypair,
}

/// Stateful account session, vault unlock, and encrypted config sync manager.
pub struct IdManager {
    config: ManagerConfig,
    client: IdHttpClient,
    secrets: Arc<dyn SecretStore>,
    adapter: Arc<dyn SyncAdapter>,
    secondary_adapters: Mutex<Vec<SecondaryNamespace>>,
    inner: Mutex<InnerState>,
    sync_lock: Mutex<()>,
    status_listeners: Mutex<Vec<StatusListener>>,
    device_poll_cancel: Mutex<Option<Arc<AtomicBool>>>,
    oauth_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pending_external_oauth: Mutex<Option<PendingExternalOAuthState>>,
    debounce: Arc<(Mutex<DebounceState>, Condvar)>,
}

impl IdManager {
    /// Creates a new `IdManager` with `HybridSecretStore`.
    /// Pure-local by default: when no server URL is configured, performs zero
    /// Keychain reads and zero network calls.
    pub fn new(config: ManagerConfig, adapter: Arc<dyn SyncAdapter>) -> Result<Arc<Self>> {
        let secrets = Arc::new(HybridSecretStore::new(&config.app_id, &config.data_dir));
        Self::with_dependencies(config, IdHttpClient::default(), secrets, adapter)
    }

    /// Creates a new `IdManager` with injected HTTP client and `SecretStore` (for testing).
    pub fn with_dependencies(
        mut config: ManagerConfig,
        client: IdHttpClient,
        secrets: Arc<dyn SecretStore>,
        adapter: Arc<dyn SyncAdapter>,
    ) -> Result<Arc<Self>> {
        if config.namespace.trim().is_empty() {
            config.namespace = "default".to_string();
        }
        if config.device_name.trim().is_empty() {
            config.device_name = default_device_name();
        }

        let mut meta = load_meta(&config.meta_path)?;
        meta.app_id = config.app_id.clone();
        meta.namespace = config.namespace.clone();
        if meta.device_name.trim().is_empty() {
            meta.device_name = config.device_name.clone();
        }

        if meta.server_url.trim().is_empty() {
            if let Some(explicit) = config
                .default_server_url
                .as_deref()
                .and_then(|u| normalize_server_url(u).ok())
                .or_else(|| resolve_default_server_url(&config.app_id))
            {
                meta.server_url = explicit;
            }
        } else if let Ok(norm) = normalize_server_url(&meta.server_url) {
            meta.server_url = norm;
        } else {
            meta.server_url.clear();
        }

        let mut inner = InnerState {
            meta,
            access_token: String::new(),
            refresh_token: String::new(),
            mvk: None,
            vault_initialized: false,
            syncing: false,
            sessions: Vec::new(),
            secrets_loaded: false,
        };

        // Pure-local guard: only touch SecretStore if a server is configured AND user signed in or had prior session.
        if !inner.meta.server_url.trim().is_empty()
            && (inner.meta.user.is_some() || !inner.meta.session_id.is_empty())
        {
            load_secrets_into(&*secrets, &mut inner)?;
        }

        let manager = Arc::new(Self {
            config,
            client,
            secrets,
            adapter,
            secondary_adapters: Mutex::new(Vec::new()),
            inner: Mutex::new(inner),
            sync_lock: Mutex::new(()),
            status_listeners: Mutex::new(Vec::new()),
            device_poll_cancel: Mutex::new(None),
            oauth_cancel: Mutex::new(None),
            pending_external_oauth: Mutex::new(None),
            debounce: Arc::new((
                Mutex::new(DebounceState {
                    armed: false,
                    generation: 0,
                }),
                Condvar::new(),
            )),
        });

        Self::spawn_debounce_worker(Arc::clone(&manager));
        Ok(manager)
    }

    /// Registers a callback fired whenever status changes.
    pub fn add_status_listener(&self, listener: StatusListener) {
        if let Ok(mut list) = self.status_listeners.lock() {
            list.push(listener);
        }
    }

    /// Returns the current UI-facing `AccountStatus`.
    pub fn status(&self) -> AccountStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        build_status(&guard)
    }

    /// Activates/switches the configured ID server URL after checking `/health`.
    pub fn connect_server(&self, server_url: &str) -> Result<AccountStatus> {
        let normalized = normalize_server_url(server_url)?;
        self.client.health(&normalized)?;

        self.cancel_background_flows();

        let previous = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.server_url.clone()
        };

        if !previous.is_empty() && previous != normalized {
            let _ = self.clear_session_secrets();
        }

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if previous != normalized {
                clear_auth_meta(&mut guard);
            }
            if guard.meta.device_id.trim().is_empty() {
                guard.meta.device_id = random_token(12)?;
            }
            guard.meta.server_url = normalized;
            guard.meta.last_error.clear();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        Ok(status)
    }

    /// Handles `<app>://account/connect?server=<url>` runtime deep links.
    pub fn handle_deep_link(&self, raw_url: &str, expected_scheme: &str) -> Result<AccountStatus> {
        let server_url = parse_connect_deep_link(raw_url, expected_scheme)?;
        self.connect_server(&server_url)
    }

    /// Signs out (best-effort) and disconnects from the server, restoring pure-local mode.
    pub fn disconnect_server(&self) -> Result<AccountStatus> {
        self.cancel_background_flows();

        let (server_url, access_token, refresh_token) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.meta.server_url.clone(),
                guard.access_token.clone(),
                guard.refresh_token.clone(),
            )
        };

        if !server_url.is_empty() && (!refresh_token.is_empty() || !access_token.is_empty()) {
            let _ = self
                .client
                .logout(&server_url, &access_token, &refresh_token);
        }

        let _ = self.clear_session_secrets();

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            clear_auth_meta(&mut guard);
            guard.meta.server_url.clear();
            guard.meta.sync_paused = false;
            guard.meta.last_error.clear();
            guard.meta.last_sync_at.clear();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        Ok(status)
    }

    /// Signs out of the current account while keeping the server URL configured.
    pub fn sign_out(&self) -> Result<AccountStatus> {
        self.cancel_background_flows();

        let (server_url, access_token, refresh_token) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.meta.server_url.clone(),
                guard.access_token.clone(),
                guard.refresh_token.clone(),
            )
        };

        if !server_url.is_empty() && (!refresh_token.is_empty() || !access_token.is_empty()) {
            let _ = self
                .client
                .logout(&server_url, &access_token, &refresh_token);
        }

        let _ = self.clear_session_secrets();

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            clear_auth_meta(&mut guard);
            guard.meta.last_error.clear();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        Ok(status)
    }

    /// Starts browser OAuth2 Authorization Code + PKCE sign-in using a loopback HTTP callback.
    /// Returns the authorization URL after invoking `open_url`.
    pub fn start_browser_sign_in<F>(self: &Arc<Self>, open_url: F) -> Result<String>
    where
        F: FnOnce(&str) -> Result<()>,
    {
        let (server_url, app_id, device_id, device_name) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.meta.device_id.trim().is_empty() {
                guard.meta.device_id = random_token(12)?;
                let _ = save_meta(&self.config.meta_path, &guard.meta);
            }
            (
                guard.meta.server_url.clone(),
                guard.meta.app_id.clone(),
                guard.meta.device_id.clone(),
                guard.meta.device_name.clone(),
            )
        };

        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| IdError::Transport(format!("failed to bind loopback callback: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| IdError::Transport(format!("failed reading local addr: {e}")))?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let (code_verifier, code_challenge) = generate_pkce()?;
        let state = random_token(24)?;
        let ecdh_keypair = EphemeralEcdhKeypair::generate();
        let ecdh_pub = ecdh_keypair.public_key_b64();
        let platform = current_platform();

        let authorize_url = IdHttpClient::build_authorize_url(
            &server_url,
            &app_id,
            &device_id,
            &redirect_uri,
            &state,
            &code_challenge,
            &device_name,
            platform,
            &ecdh_pub,
        )?;

        open_url(&authorize_url)?;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self.oauth_cancel.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = slot.replace(Arc::clone(&cancel_flag)) {
                prev.store(true, Ordering::Release);
            }
        }

        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            loop {
                if cancel_flag.load(Ordering::Acquire) || std::time::Instant::now() > deadline {
                    return;
                }
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let result = handle_oauth_callback_stream(
                            &mut stream,
                            &this.config.app_title,
                            &state,
                        );
                        match result {
                            Ok(code) => {
                                let exchange_res = this.finish_oauth_exchange(
                                    &server_url,
                                    &app_id,
                                    &code,
                                    &redirect_uri,
                                    &code_verifier,
                                    &code_challenge,
                                    &device_name,
                                    platform,
                                    ecdh_keypair,
                                );
                                if let Err(err) = exchange_res {
                                    this.record_error(&err.to_string());
                                }
                            }
                            Err(err) => {
                                this.record_error(&err.to_string());
                            }
                        }
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(80));
                    }
                    Err(err) => {
                        this.record_error(&format!("oauth callback listener error: {err}"));
                        return;
                    }
                }
            }
        });

        Ok(authorize_url)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_oauth_exchange(
        self: &Arc<Self>,
        server_url: &str,
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
        code_challenge: &str,
        device_name: &str,
        platform: &str,
        ecdh_keypair: EphemeralEcdhKeypair,
    ) -> Result<()> {
        let exchanged = self.client.exchange_oauth_code(
            server_url,
            client_id,
            code,
            redirect_uri,
            code_verifier,
            device_name,
            platform,
        )?;
        self.apply_token_bundle(&exchanged.tokens)?;
        if let Some(sealed) = exchanged.sealed_vault_key {
            let context = format!("oauth:{code_challenge}");
            if let Ok(mvk) =
                ecdh_keypair.finish_unwrap(&sealed.epk, &context, &sealed.ct, &sealed.iv, None)
            {
                let _ = self.store_mvk(mvk);
            }
        }
        let _ = self.refresh_status();
        let can_sync = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.mvk.is_some() && !guard.meta.sync_paused
        };
        if can_sync {
            let _ = self.sync_now();
        }
        Ok(())
    }

    /// Registers an additional `(app_id, namespace)` adapter synced alongside the primary namespace
    /// (for example `storage/default` shared S3/WebDAV profile credentials).
    pub fn register_secondary_adapter(
        &self,
        app_id: impl Into<String>,
        namespace: impl Into<String>,
        adapter: Arc<dyn SyncAdapter>,
    ) {
        let app_id = app_id.into();
        let namespace = namespace.into();
        let mut guard = self
            .secondary_adapters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard
            .iter_mut()
            .find(|item| item.app_id == app_id && item.namespace == namespace)
        {
            existing.adapter = adapter;
        } else {
            guard.push(SecondaryNamespace {
                app_id,
                namespace,
                adapter,
            });
        }
    }

    /// Prepares an external OAuth2 Authorization Code + PKCE sign-in URL (for mobile
    /// `ASWebAuthenticationSession` / custom URL scheme callbacks without a loopback HTTP server).
    pub fn prepare_external_oauth_sign_in(
        &self,
        redirect_uri: &str,
    ) -> Result<PendingExternalOAuth> {
        let redirect_uri = redirect_uri.trim().to_string();
        if redirect_uri.is_empty() || Url::parse(&redirect_uri).is_err() {
            return Err(IdError::OAuth("Redirect URI must be a valid URL.".into()));
        }

        let (server_url, app_id, device_id, device_name) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.meta.device_id.trim().is_empty() {
                guard.meta.device_id = random_token(12)?;
                let _ = save_meta(&self.config.meta_path, &guard.meta);
            }
            (
                guard.meta.server_url.clone(),
                guard.meta.app_id.clone(),
                guard.meta.device_id.clone(),
                guard.meta.device_name.clone(),
            )
        };

        let (code_verifier, code_challenge) = generate_pkce()?;
        let state = random_token(24)?;
        let ecdh_keypair = EphemeralEcdhKeypair::generate();
        let ecdh_pub = ecdh_keypair.public_key_b64();
        let platform = current_platform();

        let authorize_url = IdHttpClient::build_authorize_url(
            &server_url,
            &app_id,
            &device_id,
            &redirect_uri,
            &state,
            &code_challenge,
            &device_name,
            platform,
            &ecdh_pub,
        )?;

        {
            let mut slot = self
                .pending_external_oauth
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(PendingExternalOAuthState {
                server_url,
                client_id: app_id,
                redirect_uri: redirect_uri.clone(),
                state: state.clone(),
                code_verifier,
                code_challenge,
                device_name,
                platform: platform.to_string(),
                ecdh_keypair,
            });
        }

        Ok(PendingExternalOAuth {
            authorize_url,
            redirect_uri,
            state,
        })
    }

    /// Completes a previously prepared external OAuth2 callback URL (e.g. `quiet://auth/callback?code=...&state=...`).
    pub fn complete_external_oauth_sign_in(
        self: &Arc<Self>,
        callback_url: &str,
    ) -> Result<AccountStatus> {
        let parsed = Url::parse(callback_url.trim())
            .map_err(|e| IdError::OAuth(format!("Invalid OAuth callback URL: {e}")))?;

        let mut code = String::new();
        let mut state = String::new();
        let mut error = String::new();
        let mut error_desc = String::new();
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = v.into_owned(),
                "state" => state = v.into_owned(),
                "error" => error = v.into_owned(),
                "error_description" => error_desc = v.into_owned(),
                _ => {}
            }
        }

        if !error.is_empty() {
            let msg = if error_desc.is_empty() {
                error
            } else {
                error_desc
            };
            self.record_error(&msg);
            return Err(IdError::OAuth(msg));
        }

        let pending = self
            .pending_external_oauth
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| IdError::OAuth("No pending external sign-in session.".into()))?;

        if state != pending.state {
            let msg = "OAuth state mismatch; please try signing in again.";
            self.record_error(msg);
            return Err(IdError::OAuth(msg.into()));
        }
        if code.trim().is_empty() {
            let msg = "Missing authorization code in callback URL.";
            self.record_error(msg);
            return Err(IdError::OAuth(msg.into()));
        }

        if let Err(err) = self.finish_oauth_exchange(
            &pending.server_url,
            &pending.client_id,
            &code,
            &pending.redirect_uri,
            &pending.code_verifier,
            &pending.code_challenge,
            &pending.device_name,
            &pending.platform,
            pending.ecdh_keypair,
        ) {
            self.record_error(&err.to_string());
            return Err(err);
        }

        Ok(self.status())
    }

    /// Starts RFC 8628 Device Authorization Flow with ECDH P-256 MVK handoff.
    pub fn start_device_sign_in(self: &Arc<Self>) -> Result<PendingDeviceFlow> {
        let (server_url, app_id, device_id, device_name) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.meta.device_id.trim().is_empty() {
                guard.meta.device_id = random_token(12)?;
                let _ = save_meta(&self.config.meta_path, &guard.meta);
            }
            (
                guard.meta.server_url.clone(),
                guard.meta.app_id.clone(),
                guard.meta.device_id.clone(),
                guard.meta.device_name.clone(),
            )
        };

        self.cancel_device_poll();

        let keypair = EphemeralEcdhKeypair::generate();
        let ecdh_pub = keypair.public_key_b64();
        let mut flow = self.client.start_device_flow(
            &server_url,
            &app_id,
            &device_id,
            &device_name,
            current_platform(),
            &ecdh_pub,
        )?;
        if flow.expires_at == 0 && flow.expires_in > 0 {
            flow.expires_at = now_unix_secs() + flow.expires_in;
        }
        if flow.interval <= 0 {
            flow.interval = 5;
        }

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.pending_device = Some(flow.clone());
            guard.meta.last_error.clear();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status);

        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut slot = self
                .device_poll_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = slot.replace(Arc::clone(&cancel_flag)) {
                prev.store(true, Ordering::Release);
            }
        }

        let this = Arc::clone(self);
        let poll_flow = flow.clone();
        std::thread::spawn(move || {
            this.run_device_poll_loop(server_url, poll_flow, keypair, cancel_flag);
        });

        Ok(flow)
    }

    pub fn cancel_device_sign_in(&self) -> Result<AccountStatus> {
        self.cancel_device_poll();
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.pending_device = None;
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        Ok(status)
    }

    fn run_device_poll_loop(
        self: &Arc<Self>,
        server_url: String,
        flow: PendingDeviceFlow,
        keypair: EphemeralEcdhKeypair,
        cancel_flag: Arc<AtomicBool>,
    ) {
        let mut interval_secs = u64::try_from(flow.interval.max(1)).unwrap_or(5);
        loop {
            if sleep_interruptible(Duration::from_secs(interval_secs), &cancel_flag) {
                return;
            }
            if flow.expires_at > 0 && now_unix_secs() > flow.expires_at {
                self.clear_pending_device_with_error("Device login code expired.");
                return;
            }
            match self
                .client
                .poll_device_flow(&server_url, &flow.device_code, &flow.user_code)
            {
                Ok(DevicePollOutcome::Pending { retry_after_secs }) => {
                    if let Some(r) = retry_after_secs {
                        interval_secs = r.max(1);
                    }
                }
                Ok(DevicePollOutcome::Denied) => {
                    self.clear_pending_device_with_error("Device authorization denied.");
                    return;
                }
                Ok(DevicePollOutcome::Expired) => {
                    self.clear_pending_device_with_error("Device login code expired.");
                    return;
                }
                Ok(DevicePollOutcome::Approved(approved)) => {
                    if let Err(err) = self.apply_token_bundle(&approved.tokens) {
                        self.clear_pending_device_with_error(&err.to_string());
                        return;
                    }
                    if !approved.handoff_public_key.is_empty()
                        && !approved.handoff_ciphertext.is_empty()
                        && !approved.handoff_iv.is_empty()
                    {
                        let context = format!("device:{}", flow.user_code.trim());
                        let aad_opt = (!approved.handoff_aad.trim().is_empty())
                            .then_some(approved.handoff_aad.as_str());
                        if let Ok(mvk) = keypair.finish_unwrap(
                            &approved.handoff_public_key,
                            &context,
                            &approved.handoff_ciphertext,
                            &approved.handoff_iv,
                            aad_opt,
                        ) {
                            let _ = self.store_mvk(mvk);
                        }
                    }
                    {
                        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.meta.pending_device = None;
                        guard.meta.last_error.clear();
                        let _ = save_meta(&self.config.meta_path, &guard.meta);
                    }
                    let _ = self.refresh_status();
                    let can_sync = {
                        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.mvk.is_some() && !guard.meta.sync_paused
                    };
                    if can_sync {
                        let _ = self.sync_now();
                    } else {
                        self.emit_status(self.status());
                    }
                    return;
                }
                Err(err) => {
                    self.record_error(&err.to_string());
                }
            }
        }
    }

    fn clear_pending_device_with_error(&self, msg: &str) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.pending_device = None;
            guard.meta.last_error = msg.to_string();
            let _ = save_meta(&self.config.meta_path, &guard.meta);
            build_status(&guard)
        };
        self.emit_status(status);
    }

    /// Signs in directly with a Recovery Key and unwraps the MVK from `/v1/vault/wraps`.
    pub fn login_with_recovery_key(
        self: &Arc<Self>,
        handle: &str,
        recovery_key: &str,
    ) -> Result<AccountStatus> {
        let (server_url, app_id, device_id, device_name) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.meta.device_id.trim().is_empty() {
                guard.meta.device_id = random_token(12)?;
                let _ = save_meta(&self.config.meta_path, &guard.meta);
            }
            (
                guard.meta.server_url.clone(),
                guard.meta.app_id.clone(),
                guard.meta.device_id.clone(),
                guard.meta.device_name.clone(),
            )
        };

        let mut rec_secret = parse_recovery_key(recovery_key)?;
        let auth_verifier = derive_recovery_auth_verifier(&rec_secret)?;
        let auth_verifier_b64 = b64url_encode(&auth_verifier);

        let login_res = self.client.recovery_login(
            &server_url,
            &app_id,
            &device_id,
            handle,
            &auth_verifier_b64,
            &device_name,
            current_platform(),
        );
        let result = match login_res {
            Ok(r) => r,
            Err(e) => {
                rec_secret.zeroize();
                return Err(e);
            }
        };

        self.apply_token_bundle(&result.tokens)?;

        let unwrap_res =
            self.unwrap_vault_with_recovery_secret(&rec_secret, Some(&result.vault_wraps));
        rec_secret.zeroize();
        unwrap_res?;

        let _ = self.refresh_status();
        let can_sync = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.mvk.is_some() && !guard.meta.sync_paused
        };
        if can_sync {
            let _ = self.sync_now();
        }
        Ok(self.status())
    }

    /// Unlocks the vault for an already signed-in session using a Recovery Key.
    pub fn unlock_vault_with_recovery_key(
        self: &Arc<Self>,
        recovery_key: &str,
    ) -> Result<AccountStatus> {
        let mut rec_secret = parse_recovery_key(recovery_key)?;
        let res = self.unwrap_vault_with_recovery_secret(&rec_secret, None);
        rec_secret.zeroize();
        res?;

        let can_sync = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            !guard.meta.sync_paused
        };
        if can_sync {
            let _ = self.sync_now();
        }
        Ok(self.status())
    }

    /// Unlocks the vault for an already signed-in session using WebAuthn PRF output.
    pub fn unlock_vault_with_passkey_prf(
        self: &Arc<Self>,
        credential_id: &str,
        prf_output: &[u8],
    ) -> Result<AccountStatus> {
        let wraps = self.with_auth(|server, token| self.client.list_vault_wraps(server, token))?;
        let target = wraps
            .iter()
            .find(|w| w.wrap_type == "passkey_prf" && w.credential_id == credential_id)
            .or_else(|| wraps.iter().find(|w| w.wrap_type == "passkey_prf"))
            .ok_or(IdError::VaultNotInitialized)?;

        let prf_salt = b64url_decode(&target.prf_salt)?;
        let mut wrap_key = crate::crypto::derive_passkey_prf_wrap_key(prf_output, &prf_salt)?;
        let ct = effective_wrap_ct(target);
        let iv = effective_wrap_iv(target);
        let aad = if !target.aad.trim().is_empty() {
            target.aad.clone()
        } else {
            passkey_prf_wrap_aad(&target.credential_id)
        };
        let mvk = unwrap_mvk_packed(&wrap_key, ct, iv, &aad);
        wrap_key.zeroize();
        self.store_mvk(mvk?)?;

        let can_sync = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            !guard.meta.sync_paused
        };
        if can_sync {
            let _ = self.sync_now();
        }
        Ok(self.status())
    }

    fn unwrap_vault_with_recovery_secret(
        &self,
        rec_secret: &[u8; 20],
        inline_wraps: Option<&[SealedVaultKey]>,
    ) -> Result<()> {
        let wraps = match inline_wraps {
            Some(list) if !list.is_empty() => list.to_vec(),
            _ => self.with_auth(|server, token| self.client.list_vault_wraps(server, token))?,
        };
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.vault_initialized = !wraps.is_empty();
        }
        let rec_wrap = wraps
            .iter()
            .find(|w| w.wrap_type == "recovery")
            .ok_or(IdError::VaultNotInitialized)?;

        let mut wrap_key = derive_recovery_wrap_key(rec_secret)?;
        let ct = effective_wrap_ct(rec_wrap);
        let iv = effective_wrap_iv(rec_wrap);
        let aad = if !rec_wrap.aad.trim().is_empty() {
            rec_wrap.aad.as_str()
        } else {
            RECOVERY_WRAP_AAD
        };
        let mvk = unwrap_mvk_packed(&wrap_key, ct, iv, aad);
        wrap_key.zeroize();
        self.store_mvk(mvk?)?;
        Ok(())
    }

    /// Refreshes user profile, active sessions, and vault initialization flag.
    pub fn refresh_status(&self) -> Result<AccountStatus> {
        let (configured, has_auth) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                !guard.meta.server_url.trim().is_empty(),
                !guard.access_token.is_empty() || !guard.refresh_token.is_empty(),
            )
        };
        if !configured || !has_auth {
            return Ok(self.status());
        }

        let (user, sessions, me_wraps) =
            self.with_auth(|server, token| self.client.get_me(server, token))?;
        let wraps = if !me_wraps.is_empty() {
            me_wraps
        } else {
            self.with_auth(|server, token| self.client.list_vault_wraps(server, token))
                .unwrap_or_default()
        };

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.user = Some(user);
            if let Some(current) = sessions.iter().find(|s| s.current) {
                guard.meta.session_id = current.id.clone();
            }
            guard.sessions = sessions;
            guard.vault_initialized = guard.mvk.is_some() || !wraps.is_empty();
            guard.meta.last_error.clear();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        Ok(status)
    }

    pub fn revoke_session(&self, session_id: &str) -> Result<AccountStatus> {
        let target = session_id.trim().to_string();
        if target.is_empty() {
            return Ok(self.status());
        }
        self.with_auth(|server, token| self.client.revoke_session(server, token, &target))?;

        let is_current = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.session_id == target
        };
        if is_current {
            return self.sign_out();
        }
        self.refresh_status()
    }

    pub fn set_sync_paused(self: &Arc<Self>, paused: bool) -> Result<AccountStatus> {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.sync_paused = paused;
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        if !paused && status.signed_in && status.vault_unlocked {
            let _ = self.sync_now();
        }
        Ok(self.status())
    }

    pub fn set_include_secrets(self: &Arc<Self>, include: bool) -> Result<AccountStatus> {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.include_secrets = include;
            guard.meta.snapshot.pending_sync = guard.meta.user.is_some();
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status.clone());
        if status.signed_in && status.vault_unlocked && !status.sync_paused {
            self.schedule_debounced_sync();
        }
        Ok(status)
    }

    /// Marks local state dirty and schedules debounced encrypted sync if active.
    /// Does nothing in pure-local mode.
    pub fn notify_local_change(&self) {
        let should_schedule = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() || guard.meta.user.is_none() {
                return;
            }
            guard.meta.snapshot.pending_sync = true;
            let _ = save_meta(&self.config.meta_path, &guard.meta);
            guard.mvk.is_some() && !guard.meta.sync_paused
        };
        if should_schedule {
            self.schedule_debounced_sync();
        }
    }

    fn schedule_debounced_sync(&self) {
        let (lock, cvar) = &*self.debounce;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.armed = true;
        st.generation = st.generation.wrapping_add(1);
        cvar.notify_all();
    }

    fn spawn_debounce_worker(this: Arc<Self>) {
        let weak = Arc::downgrade(&this);
        let debounce = Arc::clone(&this.debounce);
        let delay = Duration::from_millis(this.config.debounce_ms.max(50));
        std::thread::spawn(move || {
            let (lock, cvar) = &*debounce;
            loop {
                let target_gen = {
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !st.armed {
                        if weak.upgrade().is_none() {
                            return;
                        }
                        st = cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    st.generation
                };

                loop {
                    let (st, _) = cvar
                        .wait_timeout(lock.lock().unwrap_or_else(|e| e.into_inner()), delay)
                        .unwrap_or_else(|e| e.into_inner());
                    if weak.upgrade().is_none() {
                        return;
                    }
                    if st.generation == target_gen {
                        break;
                    }
                    drop(st);
                }

                {
                    let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if st.generation != target_gen || !st.armed {
                        continue;
                    }
                    st.armed = false;
                }

                if let Some(mgr) = weak.upgrade() {
                    let _ = mgr.sync_now();
                } else {
                    return;
                }
            }
        });
    }

    /// Runs an immediate pull -> decrypt -> merge/push sync cycle across the primary namespace
    /// and any registered secondary namespaces with 409 retry handling.
    pub fn sync_now(&self) -> Result<AccountStatus> {
        let _sync_guard = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());

        let (app_id, namespace, mvk, include_secrets, prior_snapshot, prior_secondary) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.access_token.is_empty() && guard.refresh_token.is_empty() {
                return Err(IdError::NotSignedIn);
            }
            let mvk = guard.mvk.ok_or(IdError::VaultLocked)?;
            guard.syncing = true;
            guard.meta.last_error.clear();
            let snap = guard.meta.snapshot.clone();
            let sec_snaps = guard.meta.secondary_snapshots.clone();
            let status = build_status(&guard);
            drop(guard);
            self.emit_status(status);
            (
                self.config.app_id.clone(),
                self.config.namespace.clone(),
                mvk,
                self.meta_include_secrets(),
                snap,
                sec_snaps,
            )
        };

        let primary_res = self.execute_sync_cycle_with_adapter(
            &app_id,
            &namespace,
            &*self.adapter,
            &mvk,
            include_secrets,
            &prior_snapshot,
        );

        let mut secondary_updates: Vec<(String, Snapshot)> = Vec::new();
        let sync_res: Result<Snapshot> = match primary_res {
            Ok(primary_snap) => {
                let secondaries: Vec<(String, String, Arc<dyn SyncAdapter>)> = self
                    .secondary_adapters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .map(|item| {
                        (
                            item.app_id.clone(),
                            item.namespace.clone(),
                            Arc::clone(&item.adapter),
                        )
                    })
                    .collect();

                let mut sec_err: Option<IdError> = None;
                for (sec_app, sec_ns, sec_adapter) in secondaries {
                    let key = secondary_key(&sec_app, &sec_ns);
                    let sec_prior = prior_secondary.get(&key).cloned().unwrap_or_default();
                    match self.execute_sync_cycle_with_adapter(
                        &sec_app,
                        &sec_ns,
                        &*sec_adapter,
                        &mvk,
                        include_secrets,
                        &sec_prior,
                    ) {
                        Ok(sec_snap) => secondary_updates.push((key, sec_snap)),
                        Err(err) => {
                            sec_err = Some(err);
                            break;
                        }
                    }
                }
                match sec_err {
                    Some(err) => Err(err),
                    None => Ok(primary_snap),
                }
            }
            Err(err) => Err(err),
        };

        let final_status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.syncing = false;
            for (k, snap) in secondary_updates {
                guard.meta.secondary_snapshots.insert(k, snap);
            }
            match &sync_res {
                Ok(new_snap) => {
                    guard.meta.snapshot = new_snap.clone();
                    guard.meta.last_sync_at = now_rfc3339_approx();
                    guard.meta.last_error.clear();
                    let _ = save_meta(&self.config.meta_path, &guard.meta);
                }
                Err(err) => {
                    guard.meta.last_error = err.to_string();
                    let _ = save_meta(&self.config.meta_path, &guard.meta);
                }
            }
            build_status(&guard)
        };
        self.emit_status(final_status.clone());
        sync_res?;
        Ok(final_status)
    }

    /// Runs an immediate sync cycle for a single `(app_id, namespace)` (primary or registered secondary).
    pub fn sync_namespace(
        &self,
        target_app_id: &str,
        target_namespace: &str,
    ) -> Result<AccountStatus> {
        if target_app_id == self.config.app_id && target_namespace == self.config.namespace {
            return self.sync_now();
        }
        let _sync_guard = self.sync_lock.lock().unwrap_or_else(|e| e.into_inner());

        let adapter = {
            let guard = self
                .secondary_adapters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .find(|item| item.app_id == target_app_id && item.namespace == target_namespace)
                .map(|item| Arc::clone(&item.adapter))
                .ok_or_else(|| {
                    IdError::Storage(format!(
                        "No secondary adapter registered for {target_app_id}/{target_namespace}"
                    ))
                })?
        };

        let key = secondary_key(target_app_id, target_namespace);
        let (mvk, include_secrets, prior_snapshot) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if guard.access_token.is_empty() && guard.refresh_token.is_empty() {
                return Err(IdError::NotSignedIn);
            }
            let mvk = guard.mvk.ok_or(IdError::VaultLocked)?;
            guard.syncing = true;
            guard.meta.last_error.clear();
            let snap = guard
                .meta
                .secondary_snapshots
                .get(&key)
                .cloned()
                .unwrap_or_default();
            let status = build_status(&guard);
            drop(guard);
            self.emit_status(status);
            (mvk, self.meta_include_secrets(), snap)
        };

        let result = self.execute_sync_cycle_with_adapter(
            target_app_id,
            target_namespace,
            &*adapter,
            &mvk,
            include_secrets,
            &prior_snapshot,
        );

        let final_status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.syncing = false;
            match &result {
                Ok(new_snap) => {
                    guard.meta.secondary_snapshots.insert(key, new_snap.clone());
                    guard.meta.last_sync_at = now_rfc3339_approx();
                    guard.meta.last_error.clear();
                    let _ = save_meta(&self.config.meta_path, &guard.meta);
                }
                Err(err) => {
                    guard.meta.last_error = err.to_string();
                    let _ = save_meta(&self.config.meta_path, &guard.meta);
                }
            }
            build_status(&guard)
        };
        self.emit_status(final_status.clone());
        result?;
        Ok(final_status)
    }

    fn meta_include_secrets(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .meta
            .include_secrets
    }

    fn execute_sync_cycle_with_adapter(
        &self,
        app_id: &str,
        namespace: &str,
        adapter: &dyn SyncAdapter,
        mvk: &[u8; 32],
        include_secrets: bool,
        prior_snapshot: &Snapshot,
    ) -> Result<Snapshot> {
        let local_payload = adapter.export_local(include_secrets)?;
        let remote =
            self.with_auth(|s, tok| self.client.get_app_config(s, tok, app_id, namespace))?;

        if !remote.exists || remote.revision == 0 || remote.ciphertext.is_empty() {
            return self.push_payload_with_adapter(
                app_id,
                namespace,
                adapter,
                mvk,
                include_secrets,
                0,
                &local_payload,
            );
        }

        let remote_payload = decrypt_config_payload(
            mvk,
            app_id,
            namespace,
            remote.revision,
            &remote.ciphertext,
            &remote.iv,
        )?;

        let local_bytes = canonical_json_bytes(&local_payload)?;
        let remote_bytes = canonical_json_bytes(&remote_payload)?;
        let prior_bytes = if prior_snapshot.has_payload {
            canonical_json_bytes(&prior_snapshot.payload).ok()
        } else {
            None
        };

        let local_unchanged = prior_bytes
            .as_ref()
            .is_some_and(|prev| prev == &local_bytes);

        if local_bytes == remote_bytes {
            return Ok(Snapshot {
                revision: remote.revision,
                ciphertext: remote.ciphertext,
                iv: remote.iv,
                updated_at: remote.updated_at,
                payload: remote_payload,
                has_payload: true,
                pending_sync: false,
            });
        }

        // If local hasn't changed since last sync and server has newer revision, take remote directly.
        if prior_snapshot.has_payload
            && remote.revision > prior_snapshot.revision
            && local_unchanged
        {
            adapter.apply_remote(&remote_payload, include_secrets)?;
            return Ok(Snapshot {
                revision: remote.revision,
                ciphertext: remote.ciphertext,
                iv: remote.iv,
                updated_at: remote.updated_at,
                payload: remote_payload,
                has_payload: true,
                pending_sync: false,
            });
        }

        let merged = adapter.merge(&local_payload, &remote_payload, include_secrets)?;
        let merged_bytes = canonical_json_bytes(&merged)?;

        if merged_bytes == remote_bytes {
            adapter.apply_remote(&merged, include_secrets)?;
            return Ok(Snapshot {
                revision: remote.revision,
                ciphertext: remote.ciphertext,
                iv: remote.iv,
                updated_at: remote.updated_at,
                payload: merged,
                has_payload: true,
                pending_sync: false,
            });
        }

        if merged_bytes != local_bytes {
            adapter.apply_remote(&merged, include_secrets)?;
        }

        self.push_payload_with_adapter(
            app_id,
            namespace,
            adapter,
            mvk,
            include_secrets,
            remote.revision,
            &merged,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn push_payload_with_adapter(
        &self,
        app_id: &str,
        namespace: &str,
        adapter: &dyn SyncAdapter,
        mvk: &[u8; 32],
        include_secrets: bool,
        mut expected_revision: i64,
        initial_payload: &Value,
    ) -> Result<Snapshot> {
        let mut candidate = initial_payload.clone();

        for attempt in 0..=MAX_CONFLICT_RETRIES {
            let next_revision = expected_revision + 1;
            let canonical = canonical_json_bytes(&candidate)?;
            let content_hash = sha256_b64u(&canonical);
            let device_name = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.meta.device_name.clone()
            };
            let (ciphertext, iv) =
                encrypt_config_payload(mvk, app_id, namespace, next_revision, &candidate)?;

            match self.with_auth(|s, tok| {
                self.client.put_app_config(
                    s,
                    tok,
                    app_id,
                    namespace,
                    expected_revision,
                    &ciphertext,
                    &iv,
                    &content_hash,
                    &device_name,
                )
            }) {
                Ok(resp) => {
                    return Ok(Snapshot {
                        revision: resp.revision.max(next_revision),
                        ciphertext,
                        iv,
                        updated_at: resp.updated_at,
                        payload: candidate,
                        has_payload: true,
                        pending_sync: false,
                    });
                }
                Err(IdError::Conflict(conflict)) if attempt < MAX_CONFLICT_RETRIES => {
                    let fresh = if let (Some(rev), Some(ct), Some(riv)) = (
                        conflict.latest_revision,
                        conflict.latest_ciphertext.as_deref(),
                        conflict.latest_iv.as_deref(),
                    ) {
                        (
                            rev,
                            decrypt_config_payload(mvk, app_id, namespace, rev, ct, riv)?,
                        )
                    } else {
                        let fetched = self.with_auth(|s, tok| {
                            self.client.get_app_config(s, tok, app_id, namespace)
                        })?;
                        if !fetched.exists || fetched.revision == 0 {
                            expected_revision = 0;
                            continue;
                        }
                        let dec = decrypt_config_payload(
                            mvk,
                            app_id,
                            namespace,
                            fetched.revision,
                            &fetched.ciphertext,
                            &fetched.iv,
                        )?;
                        (fetched.revision, dec)
                    };

                    expected_revision = fresh.0;
                    candidate = adapter.merge(&candidate, &fresh.1, include_secrets)?;
                    adapter.apply_remote(&candidate, include_secrets)?;
                }
                Err(err) => return Err(err),
            }
        }

        Err(IdError::Storage("exhausted sync conflict retries".into()))
    }

    fn with_auth<T, F>(&self, op: F) -> Result<T>
    where
        F: Fn(&str, &str) -> Result<T>,
    {
        let (server_url, access_token) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.meta.server_url.trim().is_empty() {
                return Err(IdError::ServerNotConfigured);
            }
            if !guard.secrets_loaded {
                load_secrets_into(&*self.secrets, &mut guard)?;
            }
            (guard.meta.server_url.clone(), guard.access_token.clone())
        };

        if !access_token.is_empty() {
            match op(&server_url, &access_token) {
                Ok(v) => return Ok(v),
                Err(IdError::Unauthorized) => {}
                Err(e) => return Err(e),
            }
        }

        let refreshed_access = self.refresh_access_token(&server_url)?;
        op(&server_url, &refreshed_access)
    }

    fn refresh_access_token(&self, server_url: &str) -> Result<String> {
        let refresh_token = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.refresh_token.clone()
        };
        if refresh_token.trim().is_empty() {
            return Err(IdError::Unauthorized);
        }

        match self.client.refresh_token(server_url, &refresh_token) {
            Ok(bundle) => {
                self.apply_token_bundle(&bundle)?;
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                Ok(guard.access_token.clone())
            }
            Err(IdError::Unauthorized) => {
                let _ = self.clear_session_secrets();
                let status = {
                    let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    clear_auth_meta(&mut guard);
                    guard.meta.last_error = "Session expired; sign in again.".to_string();
                    let _ = save_meta(&self.config.meta_path, &guard.meta);
                    build_status(&guard)
                };
                self.emit_status(status);
                Err(IdError::Unauthorized)
            }
            Err(e) => Err(e),
        }
    }

    fn apply_token_bundle(&self, bundle: &TokenBundle) -> Result<()> {
        if !bundle.access_token.is_empty() {
            self.secrets
                .set(SECRET_ACCESS_TOKEN, &bundle.access_token)?;
        }
        if !bundle.refresh_token.is_empty() {
            self.secrets
                .set(SECRET_REFRESH_TOKEN, &bundle.refresh_token)?;
        }

        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !bundle.access_token.is_empty() {
                guard.access_token = bundle.access_token.clone();
            }
            if !bundle.refresh_token.is_empty() {
                guard.refresh_token = bundle.refresh_token.clone();
            }
            if bundle.expires_in > 0 {
                guard.meta.token_expires_at = now_unix_secs() + bundle.expires_in;
            }
            if !bundle.session_id.is_empty() {
                guard.meta.session_id = bundle.session_id.clone();
            }
            if let Some(u) = &bundle.user {
                guard.meta.user = Some(u.clone());
            }
            guard.secrets_loaded = true;
            save_meta(&self.config.meta_path, &guard.meta)?;
            build_status(&guard)
        };
        self.emit_status(status);
        Ok(())
    }

    fn store_mvk(&self, mvk: [u8; 32]) -> Result<()> {
        let b64 = b64url_encode(&mvk);
        self.secrets.set(SECRET_MVK, &b64)?;
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.mvk = Some(mvk);
            guard.vault_initialized = true;
            guard.secrets_loaded = true;
            build_status(&guard)
        };
        self.emit_status(status);
        Ok(())
    }

    fn clear_session_secrets(&self) -> Result<()> {
        self.secrets.delete(SECRET_ACCESS_TOKEN)?;
        self.secrets.delete(SECRET_REFRESH_TOKEN)?;
        self.secrets.delete(SECRET_MVK)?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.access_token.zeroize();
        guard.refresh_token.zeroize();
        if let Some(mut old_mvk) = guard.mvk.take() {
            old_mvk.zeroize();
        }
        guard.secrets_loaded = false;
        Ok(())
    }

    fn cancel_background_flows(&self) {
        self.cancel_device_poll();
        if let Ok(mut slot) = self.oauth_cancel.lock() {
            if let Some(flag) = slot.take() {
                flag.store(true, Ordering::Release);
            }
        }
        if let Ok(mut slot) = self.pending_external_oauth.lock() {
            *slot = None;
        }
    }

    fn cancel_device_poll(&self) {
        if let Ok(mut slot) = self.device_poll_cancel.lock() {
            if let Some(flag) = slot.take() {
                flag.store(true, Ordering::Release);
            }
        }
    }

    fn record_error(&self, msg: &str) {
        let status = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.meta.last_error = msg.to_string();
            let _ = save_meta(&self.config.meta_path, &guard.meta);
            build_status(&guard)
        };
        self.emit_status(status);
    }

    fn emit_status(&self, status: AccountStatus) {
        let listeners = self
            .status_listeners
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default();
        for cb in listeners {
            cb(status.clone());
        }
    }
}

fn load_secrets_into(store: &dyn SecretStore, inner: &mut InnerState) -> Result<()> {
    if let Some(acc) = store.get(SECRET_ACCESS_TOKEN)? {
        inner.access_token = acc;
    }
    if let Some(ref_tok) = store.get(SECRET_REFRESH_TOKEN)? {
        inner.refresh_token = ref_tok;
    }
    if let Some(mvk_b64) = store.get(SECRET_MVK)? {
        if let Ok(raw) = b64url_decode(&mvk_b64) {
            if raw.len() == 32 {
                let mut arr = [0u8; 32];
                arr.copy_from_slice(&raw);
                inner.mvk = Some(arr);
                inner.vault_initialized = true;
            }
        }
    }
    inner.secrets_loaded = true;
    Ok(())
}

fn clear_auth_meta(inner: &mut InnerState) {
    inner.meta.user = None;
    inner.meta.session_id.clear();
    inner.meta.token_expires_at = 0;
    inner.meta.pending_device = None;
    inner.meta.snapshot = Snapshot::default();
    inner.meta.secondary_snapshots.clear();
    inner.sessions.clear();
    inner.vault_initialized = false;
}

fn secondary_key(app_id: &str, namespace: &str) -> String {
    format!("{app_id}/{namespace}")
}

fn build_status(inner: &InnerState) -> AccountStatus {
    let configured = !inner.meta.server_url.trim().is_empty();
    let signed_in = configured
        && (inner.meta.user.is_some()
            || !inner.access_token.is_empty()
            || !inner.refresh_token.is_empty());
    AccountStatus {
        configured,
        server_url: inner.meta.server_url.clone(),
        app_id: inner.meta.app_id.clone(),
        namespace: inner.meta.namespace.clone(),
        signed_in,
        vault_unlocked: signed_in && inner.mvk.is_some(),
        vault_initialized: inner.vault_initialized,
        sync_paused: inner.meta.sync_paused,
        include_secrets: inner.meta.include_secrets,
        syncing: inner.syncing,
        pending_sync: inner.meta.snapshot.pending_sync,
        revision: inner.meta.snapshot.revision,
        secondary_revisions: inner
            .meta
            .secondary_snapshots
            .iter()
            .map(|(k, v)| (k.clone(), v.revision))
            .collect(),
        last_sync_at: inner.meta.last_sync_at.clone(),
        last_error: inner.meta.last_error.clone(),
        device_id: inner.meta.device_id.clone(),
        device_name: inner.meta.device_name.clone(),
        user: inner.meta.user.clone(),
        pending_device: inner.meta.pending_device.clone(),
        sessions: inner.sessions.clone(),
    }
}

fn load_meta(path: &PathBuf) -> Result<AccountMeta> {
    match fs::read_to_string(path) {
        Ok(raw) if !raw.trim().is_empty() => Ok(serde_json::from_str(&raw)?),
        Ok(_) => Ok(AccountMeta::default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(AccountMeta::default()),
        Err(e) => Err(IdError::Storage(format!(
            "failed reading {}: {e}",
            path.display()
        ))),
    }
}

fn save_meta(path: &PathBuf, meta: &AccountMeta) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            IdError::Storage(format!("failed creating dir {}: {e}", parent.display()))
        })?;
    }
    let tmp = path.with_extension("tmp");
    let data = serde_json::to_vec_pretty(meta)?;
    fs::write(&tmp, data)
        .map_err(|e| IdError::Storage(format!("failed writing {}: {e}", tmp.display())))?;
    fs::rename(&tmp, path)
        .map_err(|e| IdError::Storage(format!("failed renaming {}: {e}", path.display())))?;
    Ok(())
}

fn effective_wrap_ct(wrap: &SealedVaultKey) -> &str {
    if !wrap.wrapped_mvk.trim().is_empty() {
        wrap.wrapped_mvk.as_str()
    } else {
        wrap.ciphertext.as_str()
    }
}

fn effective_wrap_iv(wrap: &SealedVaultKey) -> &str {
    if !wrap.wrap_iv.trim().is_empty() {
        wrap.wrap_iv.as_str()
    } else {
        wrap.iv.as_str()
    }
}

fn handle_oauth_callback_stream(
    stream: &mut std::net::TcpStream,
    app_title: &str,
    expected_state: &str,
) -> Result<String> {
    let mut buf = [0u8; 8192];
    let n = stream
        .read(&mut buf)
        .map_err(|e| IdError::OAuth(format!("failed reading callback request: {e}")))?;
    let req_text = String::from_utf8_lossy(&buf[..n]);
    let first_line = req_text.lines().next().unwrap_or("");
    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
    let parsed = Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|e| IdError::OAuth(format!("invalid callback URL: {e}")))?;

    let mut code = None;
    let mut state = None;
    let mut error = None;
    let mut error_desc = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            "error_description" => error_desc = Some(v.into_owned()),
            _ => {}
        }
    }

    if let Some(err_code) = error {
        let msg = error_desc.unwrap_or(err_code);
        let html = callback_html(app_title, Some(&msg));
        let _ = write_http_html(stream, 400, &html);
        return Err(IdError::OAuth(msg));
    }

    if state.as_deref() != Some(expected_state) {
        let html = callback_html(app_title, Some("State mismatch."));
        let _ = write_http_html(stream, 400, &html);
        return Err(IdError::OAuth("OAuth state mismatch".into()));
    }

    let Some(auth_code) = code.filter(|s| !s.is_empty()) else {
        let html = callback_html(app_title, Some("Missing authorization code."));
        let _ = write_http_html(stream, 400, &html);
        return Err(IdError::OAuth("missing authorization code".into()));
    };

    let html = callback_html(app_title, None);
    let _ = write_http_html(stream, 200, &html);
    Ok(auth_code)
}

fn write_http_html(
    stream: &mut std::net::TcpStream,
    status: u16,
    body: &str,
) -> std::io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn sleep_interruptible(dur: Duration, cancel: &AtomicBool) -> bool {
    let step = Duration::from_millis(50);
    let mut elapsed = Duration::ZERO;
    while elapsed < dur {
        if cancel.load(Ordering::Acquire) {
            return true;
        }
        let chunk = (dur - elapsed).min(step);
        std::thread::sleep(chunk);
        elapsed += chunk;
    }
    cancel.load(Ordering::Acquire)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

fn now_rfc3339_approx() -> String {
    format!("{}Z", now_unix_secs())
}

fn default_device_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Desktop".to_string())
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "desktop"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{aes_gcm_encrypt_b64, random_key32};
    use serde_json::json;
    use std::collections::HashMap;
    use std::io::BufRead;

    struct FakeAdapter {
        local: Mutex<Value>,
        merge_strategy: fn(&Value, &Value) -> Value,
    }

    impl SyncAdapter for FakeAdapter {
        fn export_local(&self, _include_secrets: bool) -> Result<Value> {
            Ok(self.local.lock().unwrap().clone())
        }

        fn merge(&self, local: &Value, remote: &Value, _include_secrets: bool) -> Result<Value> {
            Ok((self.merge_strategy)(local, remote))
        }

        fn apply_remote(&self, payload: &Value, _include_secrets: bool) -> Result<()> {
            *self.local.lock().unwrap() = payload.clone();
            Ok(())
        }
    }

    #[derive(Default)]
    struct MockServerState {
        remote_rev: i64,
        remote_ct: String,
        remote_iv: String,
        storage_rev: i64,
        storage_ct: String,
        storage_iv: String,
        conflict_once: bool,
        refresh_count: usize,
        require_new_token: bool,
    }

    fn spawn_mock_server(
        mvk: [u8; 32],
        rec_secret: [u8; 20],
        initial_state: MockServerState,
    ) -> (String, Arc<Mutex<MockServerState>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(initial_state));
        let st = Arc::clone(&state);

        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");

                let mut content_len = 0usize;
                let mut auth_header = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("content-length:") {
                        content_len = rest.trim().parse::<usize>().unwrap_or(0);
                    }
                    if let Some(rest) = lower.strip_prefix("authorization:") {
                        auth_header = rest.trim().to_string();
                    }
                }
                let mut body_buf = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body_buf);
                }

                let mut g = st.lock().unwrap();
                let (status, resp_body) = match (method, path) {
                    ("GET", "/health") => (200, json!({"ok": true}).to_string()),
                    ("POST", "/v1/auth/recovery/login") => (
                        200,
                        json!({
                            "accessToken": "acc-1",
                            "refreshToken": "ref-1",
                            "expiresIn": 3600,
                            "sessionId": "sess-1",
                            "user": { "id": "u-1", "handle": "alice", "displayName": "Alice" }
                        })
                        .to_string(),
                    ),
                    ("POST", "/v1/auth/token/refresh") => {
                        g.refresh_count += 1;
                        g.require_new_token = false;
                        (
                            200,
                            json!({
                                "accessToken": "acc-2",
                                "refreshToken": "ref-2",
                                "expiresIn": 3600,
                                "sessionId": "sess-1",
                                "user": { "id": "u-1", "handle": "alice", "displayName": "Alice" }
                            })
                            .to_string(),
                        )
                    }
                    ("POST", "/v1/auth/logout") => (200, json!({"ok": true}).to_string()),
                    ("GET", "/v1/auth/me") => {
                        if g.require_new_token && auth_header != "bearer acc-2" {
                            (401, json!({"error": {"code": "unauthorized"}}).to_string())
                        } else {
                            (
                                200,
                                json!({
                                    "user": { "id": "u-1", "handle": "alice", "displayName": "Alice" },
                                    "sessions": [
                                        { "id": "sess-1", "deviceName": "TestMac", "platform": "macos", "current": true }
                                    ]
                                })
                                .to_string(),
                            )
                        }
                    }
                    ("GET", "/v1/vault/wraps") => {
                        let wrap_key = derive_recovery_wrap_key(&rec_secret).unwrap();
                        let (ct, iv) =
                            aes_gcm_encrypt_b64(&wrap_key, &mvk, RECOVERY_WRAP_AAD).unwrap();
                        (
                            200,
                            json!({
                                "wraps": [{
                                    "id": "wrap-1",
                                    "kind": "recovery",
                                    "wrappedMvk": format!("v1:{iv}:{ct}"),
                                    "aad": RECOVERY_WRAP_AAD
                                }]
                            })
                            .to_string(),
                        )
                    }
                    ("GET", "/v1/apps/zoet/config/default") => {
                        if g.require_new_token && auth_header != "bearer acc-2" {
                            (401, json!({"error": {"code": "unauthorized"}}).to_string())
                        } else if g.remote_rev == 0 {
                            (404, json!({"error": {"code": "not_found"}}).to_string())
                        } else {
                            (
                                200,
                                json!({
                                    "revision": g.remote_rev,
                                    "unchanged": false,
                                    "snapshot": {
                                        "revision": g.remote_rev,
                                        "ciphertext": g.remote_ct,
                                        "iv": g.remote_iv,
                                        "updatedAt": 1766966400
                                    }
                                })
                                .to_string(),
                            )
                        }
                    }
                    ("PUT", "/v1/apps/zoet/config/default") => {
                        let req: Value = serde_json::from_slice(&body_buf).unwrap();
                        let exp = req["baseRevision"].as_i64().unwrap_or(0);
                        assert!(req["contentHash"].as_str().unwrap_or("").len() >= 16);
                        if g.conflict_once || exp != g.remote_rev {
                            g.conflict_once = false;
                            if g.remote_rev == 0 {
                                let (ct, iv) = encrypt_config_payload(
                                    &mvk,
                                    "zoet",
                                    "default",
                                    1,
                                    &json!({"theme": "light", "remoteOnly": true}),
                                )
                                .unwrap();
                                g.remote_rev = 1;
                                g.remote_ct = ct;
                                g.remote_iv = iv;
                            }
                            (
                                409,
                                json!({
                                    "error": "revision_conflict",
                                    "revision": g.remote_rev,
                                    "latest": {
                                        "revision": g.remote_rev,
                                        "ciphertext": g.remote_ct,
                                        "iv": g.remote_iv,
                                        "updatedAt": 1766966401
                                    }
                                })
                                .to_string(),
                            )
                        } else {
                            g.remote_rev = exp + 1;
                            g.remote_ct = req["ciphertext"].as_str().unwrap().to_string();
                            g.remote_iv = req["iv"].as_str().unwrap().to_string();
                            (
                                200,
                                json!({
                                    "ok": true,
                                    "revision": g.remote_rev,
                                    "updatedAt": 1766966402
                                })
                                .to_string(),
                            )
                        }
                    }
                    ("GET", "/v1/apps/storage/config/default") => {
                        if g.storage_rev == 0 {
                            (404, json!({"error": {"code": "not_found"}}).to_string())
                        } else {
                            (
                                200,
                                json!({
                                    "revision": g.storage_rev,
                                    "unchanged": false,
                                    "snapshot": {
                                        "revision": g.storage_rev,
                                        "ciphertext": g.storage_ct,
                                        "iv": g.storage_iv,
                                        "updatedAt": 1766966400
                                    }
                                })
                                .to_string(),
                            )
                        }
                    }
                    ("PUT", "/v1/apps/storage/config/default") => {
                        let req: Value = serde_json::from_slice(&body_buf).unwrap();
                        let exp = req["baseRevision"].as_i64().unwrap_or(0);
                        g.storage_rev = exp + 1;
                        g.storage_ct = req["ciphertext"].as_str().unwrap().to_string();
                        g.storage_iv = req["iv"].as_str().unwrap().to_string();
                        (
                            200,
                            json!({
                                "ok": true,
                                "revision": g.storage_rev,
                                "updatedAt": 1766966403
                            })
                            .to_string(),
                        )
                    }
                    ("POST", "/v1/oauth/token") => (
                        200,
                        json!({
                            "accessToken": "acc-oauth",
                            "refreshToken": "ref-oauth",
                            "expiresIn": 3600,
                            "sessionId": "sess-oauth",
                            "user": { "id": "u-1", "handle": "alice", "displayName": "Alice" }
                        })
                        .to_string(),
                    ),
                    _ => (404, json!({}).to_string()),
                };

                let reply = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });

        (format!("http://{addr}"), state)
    }

    #[test]
    fn pure_local_default_never_touches_keychain_or_network() {
        struct BombSecretStore;
        impl SecretStore for BombSecretStore {
            fn get(&self, _key: &str) -> Result<Option<String>> {
                panic!("must not read secrets in pure-local mode");
            }
            fn set(&self, _key: &str, _value: &str) -> Result<()> {
                panic!("must not write secrets in pure-local mode");
            }
            fn delete(&self, _key: &str) -> Result<()> {
                panic!("must not delete secrets in pure-local mode");
            }
        }

        let dir = std::env::temp_dir().join(format!("id-mgr-local-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let adapter = Arc::new(FakeAdapter {
            local: Mutex::new(json!({})),
            merge_strategy: |l, _| l.clone(),
        });
        let cfg = ManagerConfig::new("zoet", "Zoet", dir.clone());
        let mgr = IdManager::with_dependencies(
            cfg,
            IdHttpClient::default(),
            Arc::new(BombSecretStore),
            adapter,
        )
        .unwrap();

        let st = mgr.status();
        assert!(!st.configured);
        assert!(!st.signed_in);
        mgr.notify_local_change();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovery_login_sync_conflict_refresh_and_disconnect_flow() {
        let dir = std::env::temp_dir().join(format!("id-mgr-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mvk = random_key32().unwrap();
        let rec_secret = [7u8; 20];
        let rec_key = crate::crypto::format_recovery_key(&rec_secret);

        let (server_url, srv_state) = spawn_mock_server(
            mvk,
            rec_secret,
            MockServerState {
                conflict_once: true,
                ..Default::default()
            },
        );

        let adapter = Arc::new(FakeAdapter {
            local: Mutex::new(json!({"localSetting": "abc"})),
            merge_strategy: |local, remote| {
                let mut out = HashMap::new();
                if let Some(m) = remote.as_object() {
                    for (k, v) in m {
                        out.insert(k.clone(), v.clone());
                    }
                }
                if let Some(m) = local.as_object() {
                    for (k, v) in m {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Value::Object(out.into_iter().collect())
            },
        });

        let secrets = Arc::new(crate::secret::MemorySecretStore::new());
        let mgr = IdManager::with_dependencies(
            ManagerConfig::new("zoet", "Zoet", dir.clone()),
            IdHttpClient::default(),
            secrets,
            adapter.clone(),
        )
        .unwrap();

        mgr.handle_deep_link(
            &format!("zoet://account/connect?server={server_url}"),
            "zoet",
        )
        .unwrap();
        let st = mgr.login_with_recovery_key("alice", &rec_key).unwrap();
        assert!(st.configured);
        assert!(st.signed_in);
        assert!(st.vault_unlocked);
        assert_eq!(st.revision, 2);

        let merged_local = adapter.export_local(false).unwrap();
        assert_eq!(merged_local["localSetting"], "abc");
        assert_eq!(merged_local["remoteOnly"], true);

        // Force 401 -> token refresh -> retry
        srv_state.lock().unwrap().require_new_token = true;
        let st2 = mgr.refresh_status().unwrap();
        assert_eq!(st2.user.unwrap().handle, "alice");
        assert_eq!(srv_state.lock().unwrap().refresh_count, 1);

        // Disconnect restores pure-local mode
        let st3 = mgr.disconnect_server().unwrap();
        assert!(!st3.configured);
        assert!(!st3.signed_in);
        assert!(!st3.vault_unlocked);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn secondary_namespace_and_external_oauth_flow() {
        let dir = std::env::temp_dir().join(format!("id-mgr-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mvk = random_key32().unwrap();
        let rec_secret = [9u8; 20];
        let rec_key = crate::crypto::format_recovery_key(&rec_secret);
        let (server_url, srv_state) =
            spawn_mock_server(mvk, rec_secret, MockServerState::default());

        let primary = Arc::new(FakeAdapter {
            local: Mutex::new(json!({"theme": "ink"})),
            merge_strategy: |l, _| l.clone(),
        });
        let storage = Arc::new(FakeAdapter {
            local: Mutex::new(json!({"s3": {"bucket": "my-vault"}})),
            merge_strategy: |l, _| l.clone(),
        });

        let mgr = IdManager::with_dependencies(
            ManagerConfig::new("zoet", "Zoet", dir.clone()),
            IdHttpClient::default(),
            Arc::new(crate::secret::MemorySecretStore::new()),
            primary,
        )
        .unwrap();
        mgr.register_secondary_adapter("storage", "default", storage);
        mgr.connect_server(&server_url).unwrap();

        let pending = mgr
            .prepare_external_oauth_sign_in("quiet://auth/callback")
            .unwrap();
        assert!(pending
            .authorize_url
            .contains("redirect_uri=quiet%3A%2F%2Fauth%2Fcallback"));

        let signed_in = mgr
            .complete_external_oauth_sign_in(&format!(
                "quiet://auth/callback?code=abc123&state={}",
                pending.state
            ))
            .unwrap();
        assert!(signed_in.signed_in);
        assert!(!signed_in.vault_unlocked);

        let unlocked = mgr.unlock_vault_with_recovery_key(&rec_key).unwrap();
        assert!(unlocked.vault_unlocked);
        assert_eq!(unlocked.revision, 1);
        assert_eq!(
            unlocked.secondary_revisions.get("storage/default"),
            Some(&1)
        );
        assert_eq!(srv_state.lock().unwrap().storage_rev, 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
