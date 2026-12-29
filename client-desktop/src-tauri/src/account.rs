use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use id_client::{AccountStatus, IdManager, ManagerConfig, PendingDeviceFlow, SyncAdapter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::config::{default_device_name, DesktopConfig, SavedForwardRule};

pub const WAYSTONE_SYNC_NAMESPACE: &str = "waystone/default";
pub const WAYSTONE_APP_ID: &str = "waystone";
pub const WAYSTONE_APP_TITLE: &str = "Waystone";
pub const WAYSTONE_DEEP_LINK_SCHEME: &str = "waystone";
pub const DEFAULT_MAX_BITRATE_BPS: u32 = 8_000_000;
const MAX_ALLOWED_BITRATE_BPS: u32 = 50_000_000;

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn default_codec() -> String {
    "h264".to_string()
}

fn default_width() -> u32 {
    1920
}

fn default_height() -> u32 {
    1080
}

fn default_fps() -> u32 {
    60
}

fn default_audio() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StreamPreferences {
    #[serde(default = "default_codec")]
    pub codec: String,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_audio")]
    pub audio: bool,
    #[serde(default)]
    pub max_bitrate_bps: u32,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for StreamPreferences {
    fn default() -> Self {
        Self {
            codec: default_codec(),
            width: default_width(),
            height: default_height(),
            fps: default_fps(),
            audio: default_audio(),
            max_bitrate_bps: DEFAULT_MAX_BITRATE_BPS,
            updated_at_ms: 0,
        }
    }
}

impl StreamPreferences {
    pub fn normalized(mut self) -> Self {
        self.codec = match self.codec.trim().to_ascii_lowercase().as_str() {
            "h265" | "hevc" => "h265".to_string(),
            _ => "h264".to_string(),
        };
        if self.width < 640 || self.width > 7680 {
            self.width = default_width();
        }
        if self.height < 480 || self.height > 4320 {
            self.height = default_height();
        }
        self.fps = match self.fps {
            30 | 45 | 60 | 90 | 120 => self.fps,
            _ => default_fps(),
        };
        if self.max_bitrate_bps > MAX_ALLOWED_BITRATE_BPS {
            self.max_bitrate_bps = MAX_ALLOWED_BITRATE_BPS;
        }
        self
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw)
            .map(Self::normalized)
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let clean = self.clone().normalized();
        write_json_pretty(path, &clean)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDeviceRecord {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub role: String,
    /// Public Ed25519 verifying key in lowercase hex. Private keys are never synced.
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
struct PairingSyncRecord {
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    turn: String,
    #[serde(default)]
    fingerprint: String,
    #[serde(default)]
    updated_at_ms: i64,
}

impl PairingSyncRecord {
    fn is_valid(&self) -> bool {
        !self.endpoint.trim().is_empty() && !self.fingerprint.trim().is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SyncedForwardRule {
    pub id: String,
    pub label: String,
    #[serde(alias = "local_port")]
    pub local_port: u16,
    #[serde(alias = "remote_port")]
    pub remote_port: u16,
    #[serde(default = "default_true", alias = "auto_start")]
    pub auto_start: bool,
}

fn default_true() -> bool {
    true
}

impl From<&SavedForwardRule> for SyncedForwardRule {
    fn from(r: &SavedForwardRule) -> Self {
        Self {
            id: r.id.clone(),
            label: r.label.clone(),
            local_port: r.local_port,
            remote_port: r.remote_port,
            auto_start: r.auto_start,
        }
    }
}

impl From<SyncedForwardRule> for SavedForwardRule {
    fn from(r: SyncedForwardRule) -> Self {
        Self {
            id: r.id,
            label: r.label,
            local_port: r.local_port,
            remote_port: r.remote_port,
            auto_start: r.auto_start,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WaystoneSyncPayload {
    #[serde(default = "default_schema")]
    schema: u32,
    #[serde(default)]
    pairing: Option<PairingSyncRecord>,
    #[serde(default)]
    trusted_devices: BTreeMap<String, TrustedDeviceRecord>,
    #[serde(default)]
    forwards: BTreeMap<String, Vec<SyncedForwardRule>>,
    #[serde(default)]
    stream_prefs: StreamPreferences,
}

fn default_schema() -> u32 {
    1
}

impl Default for WaystoneSyncPayload {
    fn default() -> Self {
        Self {
            schema: 1,
            pairing: None,
            trusted_devices: BTreeMap::new(),
            forwards: BTreeMap::new(),
            stream_prefs: StreamPreferences::default(),
        }
    }
}

fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

pub fn load_trusted_devices(path: &Path) -> BTreeMap<String, TrustedDeviceRecord> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_trusted_devices(
    path: &Path,
    map: &BTreeMap<String, TrustedDeviceRecord>,
) -> Result<()> {
    write_json_pretty(path, map)
}

fn sort_forwards_map(
    forwards: &HashMap<String, Vec<SavedForwardRule>>,
) -> BTreeMap<String, Vec<SyncedForwardRule>> {
    let mut out = BTreeMap::new();
    for (peer_id, rules) in forwards {
        if !peer_id.trim().is_empty() {
            out.insert(
                peer_id.clone(),
                rules.iter().map(SyncedForwardRule::from).collect(),
            );
        }
    }
    out
}

fn sanitize_payload(mut payload: WaystoneSyncPayload) -> WaystoneSyncPayload {
    payload.schema = 1;
    payload.pairing = payload.pairing.and_then(|mut p| {
        p.endpoint = p.endpoint.trim().to_string();
        p.turn = p.turn.trim().to_string();
        p.fingerprint = p.fingerprint.trim().to_string();
        p.is_valid().then_some(p)
    });
    let mut clean_devices = BTreeMap::new();
    for (key, mut rec) in payload.trusted_devices {
        let id = if rec.id.trim().is_empty() {
            key.trim().to_string()
        } else {
            rec.id.trim().to_string()
        };
        if id.is_empty() {
            continue;
        }
        rec.id = id.clone();
        rec.name = rec.name.trim().to_string();
        rec.platform = rec.platform.trim().to_string();
        rec.role = rec.role.trim().to_string();
        rec.public_key = rec.public_key.trim().to_ascii_lowercase();
        clean_devices.insert(id, rec);
    }
    payload.trusted_devices = clean_devices;
    payload.forwards.retain(|k, _| !k.trim().is_empty());
    payload.stream_prefs = payload.stream_prefs.normalized();
    payload
}

pub type RemoteAppliedCallback = Arc<dyn Fn(bool, bool) + Send + Sync>;

pub struct WaystoneSyncAdapter {
    state_dir: PathBuf,
    io_lock: Mutex<()>,
    on_remote_applied: Mutex<Option<RemoteAppliedCallback>>,
}

impl WaystoneSyncAdapter {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            io_lock: Mutex::new(()),
            on_remote_applied: Mutex::new(None),
        }
    }

    pub fn set_on_remote_applied(&self, cb: RemoteAppliedCallback) {
        *self
            .on_remote_applied
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    fn config_path(&self) -> PathBuf {
        self.state_dir.join("config.json")
    }

    fn trusted_devices_path(&self) -> PathBuf {
        self.state_dir.join("trusted-devices.json")
    }

    fn stream_prefs_path(&self) -> PathBuf {
        self.state_dir.join("stream-prefs.json")
    }

    pub fn load_stream_prefs(&self) -> StreamPreferences {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        StreamPreferences::load(&self.stream_prefs_path())
    }

    pub fn save_stream_prefs(&self, mut prefs: StreamPreferences) -> Result<StreamPreferences> {
        prefs = prefs.normalized();
        if prefs.updated_at_ms <= 0 {
            prefs.updated_at_ms = now_unix_ms();
        }
        {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
            prefs.save(&self.stream_prefs_path())?;
        }
        Ok(prefs)
    }

    /// Upserts trusted public device metadata into `trusted-devices.json`.
    /// Returns `true` only when stored records actually changed so callers do not
    /// trigger redundant sync cycles on unchanged startup reads.
    pub fn upsert_trusted_devices(&self, incoming: &[TrustedDeviceRecord]) -> Result<bool> {
        if incoming.is_empty() {
            return Ok(false);
        }
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.trusted_devices_path();
        let mut map = load_trusted_devices(&path);
        let mut changed = false;
        let now = now_unix_ms();
        for rec in incoming {
            let id = rec.id.trim();
            if id.is_empty() {
                continue;
            }
            let normalized = TrustedDeviceRecord {
                id: id.to_string(),
                name: rec.name.trim().to_string(),
                platform: rec.platform.trim().to_string(),
                role: rec.role.trim().to_string(),
                public_key: rec.public_key.trim().to_ascii_lowercase(),
                updated_at_ms: if rec.updated_at_ms > 0 {
                    rec.updated_at_ms
                } else {
                    now
                },
            };
            let should_update = match map.get(id) {
                None => true,
                Some(existing) => {
                    existing.name != normalized.name
                        || existing.platform != normalized.platform
                        || existing.role != normalized.role
                        || (!normalized.public_key.is_empty()
                            && existing.public_key != normalized.public_key)
                }
            };
            if should_update {
                let merged = if let Some(existing) = map.get(id) {
                    TrustedDeviceRecord {
                        public_key: if normalized.public_key.is_empty() {
                            existing.public_key.clone()
                        } else {
                            normalized.public_key
                        },
                        updated_at_ms: normalized.updated_at_ms.max(existing.updated_at_ms + 1),
                        ..normalized
                    }
                } else {
                    normalized
                };
                map.insert(id.to_string(), merged);
                changed = true;
            }
        }
        if changed {
            save_trusted_devices(&path, &map)?;
        }
        Ok(changed)
    }

    fn read_local_payload(&self) -> WaystoneSyncPayload {
        let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = DesktopConfig::load(&self.config_path()).ok();
        let pairing = cfg.as_ref().and_then(|c| {
            let p = PairingSyncRecord {
                endpoint: c.endpoint.clone(),
                turn: c.turn.clone(),
                fingerprint: c.fingerprint.clone(),
                updated_at_ms: c.updated_at_ms,
            };
            p.is_valid().then_some(p)
        });
        let forwards = cfg
            .as_ref()
            .map(|c| sort_forwards_map(&c.forwards))
            .unwrap_or_default();
        let trusted_devices = load_trusted_devices(&self.trusted_devices_path());
        let stream_prefs = StreamPreferences::load(&self.stream_prefs_path());
        sanitize_payload(WaystoneSyncPayload {
            schema: 1,
            pairing,
            trusted_devices,
            forwards,
            stream_prefs,
        })
    }
}

impl SyncAdapter for WaystoneSyncAdapter {
    fn export_local(&self, _include_secrets: bool) -> id_client::Result<Value> {
        let payload = self.read_local_payload();
        serde_json::to_value(payload).map_err(id_client::IdError::from)
    }

    fn merge(
        &self,
        local: &Value,
        remote: &Value,
        _include_secrets: bool,
    ) -> id_client::Result<Value> {
        let local_p: WaystoneSyncPayload =
            serde_json::from_value(local.clone()).unwrap_or_default();
        let remote_p: WaystoneSyncPayload =
            serde_json::from_value(remote.clone()).unwrap_or_default();
        let local_p = sanitize_payload(local_p);
        let remote_p = sanitize_payload(remote_p);

        let local_pairing_ts = local_p
            .pairing
            .as_ref()
            .map(|p| p.updated_at_ms)
            .unwrap_or(0);
        let remote_pairing_ts = remote_p
            .pairing
            .as_ref()
            .map(|p| p.updated_at_ms)
            .unwrap_or(0);

        let pairing = match (local_p.pairing.clone(), remote_p.pairing.clone()) {
            (None, Some(r)) => Some(r),
            (Some(l), None) => Some(l),
            (Some(l), Some(r)) => {
                if r.updated_at_ms > l.updated_at_ms {
                    Some(r)
                } else {
                    Some(l)
                }
            }
            (None, None) => None,
        };

        let mut forwards = local_p.forwards.clone();
        for (peer_id, remote_rules) in remote_p.forwards {
            match forwards.get(&peer_id) {
                None => {
                    forwards.insert(peer_id, remote_rules);
                }
                Some(local_rules) => {
                    if (remote_pairing_ts > local_pairing_ts && !remote_rules.is_empty())
                        || (local_rules.is_empty() && !remote_rules.is_empty())
                    {
                        forwards.insert(peer_id, remote_rules);
                    }
                }
            }
        }

        let mut trusted_devices = local_p.trusted_devices;
        for (id, remote_dev) in remote_p.trusted_devices {
            match trusted_devices.get(&id) {
                None => {
                    trusted_devices.insert(id, remote_dev);
                }
                Some(local_dev) => {
                    if remote_dev.updated_at_ms > local_dev.updated_at_ms
                        || (remote_dev.updated_at_ms == local_dev.updated_at_ms
                            && local_dev.public_key.is_empty()
                            && !remote_dev.public_key.is_empty())
                    {
                        let mut chosen = remote_dev;
                        if chosen.public_key.is_empty() {
                            chosen.public_key = local_dev.public_key.clone();
                        }
                        trusted_devices.insert(id, chosen);
                    }
                }
            }
        }

        let stream_prefs = if remote_p.stream_prefs.updated_at_ms
            > local_p.stream_prefs.updated_at_ms
            || (local_p.stream_prefs.updated_at_ms == 0 && remote_p.stream_prefs.updated_at_ms > 0)
        {
            remote_p.stream_prefs
        } else {
            local_p.stream_prefs
        };

        let merged = sanitize_payload(WaystoneSyncPayload {
            schema: 1,
            pairing,
            trusted_devices,
            forwards,
            stream_prefs,
        });
        serde_json::to_value(merged).map_err(id_client::IdError::from)
    }

    fn apply_remote(&self, payload: &Value, _include_secrets: bool) -> id_client::Result<()> {
        let parsed: WaystoneSyncPayload =
            serde_json::from_value(payload.clone()).unwrap_or_default();
        let clean = sanitize_payload(parsed);

        let mut config_changed = false;
        let mut prefs_changed = false;

        {
            let _guard = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());

            let devices_path = self.trusted_devices_path();
            let current_devices = load_trusted_devices(&devices_path);
            if current_devices != clean.trusted_devices && !clean.trusted_devices.is_empty() {
                let mut merged_devices = current_devices.clone();
                for (id, rec) in &clean.trusted_devices {
                    let take = match merged_devices.get(id) {
                        None => true,
                        Some(cur) => rec.updated_at_ms >= cur.updated_at_ms,
                    };
                    if take {
                        merged_devices.insert(id.clone(), rec.clone());
                    }
                }
                if merged_devices != current_devices {
                    save_trusted_devices(&devices_path, &merged_devices).map_err(|e| {
                        id_client::IdError::Storage(format!("saving trusted devices: {e}"))
                    })?;
                }
            }

            let prefs_path = self.stream_prefs_path();
            let current_prefs = StreamPreferences::load(&prefs_path);
            if clean.stream_prefs.updated_at_ms > current_prefs.updated_at_ms
                && clean.stream_prefs != current_prefs
            {
                clean.stream_prefs.save(&prefs_path).map_err(|e| {
                    id_client::IdError::Storage(format!("saving stream preferences: {e}"))
                })?;
                prefs_changed = true;
            }

            let cfg_path = self.config_path();
            let existing_cfg = DesktopConfig::load(&cfg_path).ok();
            let forwards_hash: HashMap<String, Vec<SavedForwardRule>> = clean
                .forwards
                .into_iter()
                .map(|(k, v)| (k, v.into_iter().map(SavedForwardRule::from).collect()))
                .collect();

            match (existing_cfg, clean.pairing) {
                (None, Some(pairing)) => {
                    let cfg = DesktopConfig {
                        endpoint: pairing.endpoint,
                        turn: pairing.turn,
                        fingerprint: pairing.fingerprint,
                        name: default_device_name(),
                        forwards: forwards_hash,
                        updated_at_ms: pairing.updated_at_ms.max(1),
                    };
                    cfg.save(&cfg_path).map_err(|e| {
                        id_client::IdError::Storage(format!("saving synced config: {e}"))
                    })?;
                    config_changed = true;
                }
                (Some(mut existing), Some(pairing)) => {
                    let mut updated = false;
                    if pairing.updated_at_ms >= existing.updated_at_ms
                        && (existing.endpoint != pairing.endpoint
                            || existing.turn != pairing.turn
                            || existing.fingerprint != pairing.fingerprint)
                    {
                        existing.endpoint = pairing.endpoint;
                        existing.turn = pairing.turn;
                        existing.fingerprint = pairing.fingerprint;
                        existing.updated_at_ms = pairing.updated_at_ms;
                        updated = true;
                    }
                    if existing.forwards != forwards_hash && !forwards_hash.is_empty() {
                        for (peer_id, rules) in forwards_hash {
                            if !existing.forwards.contains_key(&peer_id)
                                || pairing.updated_at_ms >= existing.updated_at_ms
                            {
                                existing.forwards.insert(peer_id, rules);
                                updated = true;
                            }
                        }
                    }
                    if updated {
                        existing.save(&cfg_path).map_err(|e| {
                            id_client::IdError::Storage(format!("updating synced config: {e}"))
                        })?;
                        config_changed = true;
                    }
                }
                (Some(mut existing), None) => {
                    if !forwards_hash.is_empty() {
                        let mut updated = false;
                        for (peer_id, rules) in forwards_hash {
                            if let std::collections::hash_map::Entry::Vacant(e) =
                                existing.forwards.entry(peer_id)
                            {
                                e.insert(rules);
                                updated = true;
                            }
                        }
                        if updated {
                            existing.save(&cfg_path).map_err(|e| {
                                id_client::IdError::Storage(format!("merging forwards config: {e}"))
                            })?;
                            config_changed = true;
                        }
                    }
                }
                (None, None) => {}
            }
        }

        if config_changed || prefs_changed {
            let cb = self
                .on_remote_applied
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(cb) = cb {
                cb(config_changed, prefs_changed);
            }
        }
        Ok(())
    }
}

pub struct WaystoneAccountService {
    manager: Arc<IdManager>,
    adapter: Arc<WaystoneSyncAdapter>,
}

impl WaystoneAccountService {
    pub fn start(state_dir: PathBuf) -> Result<Arc<Self>> {
        let mut cfg = ManagerConfig::new(
            WAYSTONE_APP_ID,
            WAYSTONE_APP_TITLE,
            state_dir.join("account"),
        );
        cfg.namespace = WAYSTONE_SYNC_NAMESPACE.to_string();
        cfg.device_name = default_device_name();
        cfg.default_server_url = std::env::var("WAYSTONE_ACCOUNT_SERVER")
            .ok()
            .or_else(|| std::env::var("ID_SERVER_URL").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let adapter = Arc::new(WaystoneSyncAdapter::new(state_dir));
        let manager = IdManager::new(cfg, adapter.clone())
            .context("initializing Waystone ID account manager")?;

        Ok(Arc::new(Self { manager, adapter }))
    }

    pub fn set_on_remote_applied(&self, cb: RemoteAppliedCallback) {
        self.adapter.set_on_remote_applied(cb);
    }

    pub fn add_status_listener<F>(&self, listener: F)
    where
        F: Fn(AccountStatus) + Send + Sync + 'static,
    {
        self.manager.add_status_listener(Arc::new(listener));
    }

    pub fn status(&self) -> AccountStatus {
        self.manager.status()
    }

    pub fn connect_server(&self, server_url: &str) -> Result<AccountStatus> {
        Ok(self.manager.connect_server(server_url)?)
    }

    pub fn disconnect_server(&self) -> Result<AccountStatus> {
        Ok(self.manager.disconnect_server()?)
    }

    pub fn handle_deep_link(&self, raw_url: &str) -> Result<AccountStatus> {
        let status = self
            .manager
            .handle_deep_link(raw_url, WAYSTONE_DEEP_LINK_SCHEME)?;
        info!("configured Waystone account server via deep link");
        Ok(status)
    }

    pub fn start_browser_sign_in(&self) -> Result<String> {
        let url = self.manager.start_browser_sign_in(open_external_url)?;
        Ok(url)
    }

    pub fn start_device_sign_in(&self) -> Result<PendingDeviceFlow> {
        Ok(self.manager.start_device_sign_in()?)
    }

    pub fn cancel_device_sign_in(&self) -> Result<AccountStatus> {
        Ok(self.manager.cancel_device_sign_in()?)
    }

    pub fn login_with_recovery_key(
        &self,
        handle: &str,
        recovery_key: &str,
    ) -> Result<AccountStatus> {
        Ok(self.manager.login_with_recovery_key(handle, recovery_key)?)
    }

    pub fn unlock_vault_with_recovery_key(&self, recovery_key: &str) -> Result<AccountStatus> {
        Ok(self.manager.unlock_vault_with_recovery_key(recovery_key)?)
    }

    pub fn refresh_status(&self) -> Result<AccountStatus> {
        Ok(self.manager.refresh_status()?)
    }

    pub fn sync_now(&self) -> Result<AccountStatus> {
        Ok(self.manager.sync_now()?)
    }

    pub fn sign_out(&self) -> Result<AccountStatus> {
        Ok(self.manager.sign_out()?)
    }

    pub fn set_sync_paused(&self, paused: bool) -> Result<AccountStatus> {
        Ok(self.manager.set_sync_paused(paused)?)
    }

    pub fn set_include_secrets(&self, include: bool) -> Result<AccountStatus> {
        Ok(self.manager.set_include_secrets(include)?)
    }

    pub fn revoke_session(&self, session_id: &str) -> Result<AccountStatus> {
        Ok(self.manager.revoke_session(session_id)?)
    }

    pub fn notify_local_change(&self) {
        self.manager.notify_local_change();
    }

    pub fn stream_prefs(&self) -> StreamPreferences {
        self.adapter.load_stream_prefs()
    }

    pub fn save_stream_prefs(&self, prefs: StreamPreferences) -> Result<StreamPreferences> {
        let saved = self.adapter.save_stream_prefs(prefs)?;
        self.manager.notify_local_change();
        Ok(saved)
    }

    pub fn record_trusted_devices(&self, devices: &[TrustedDeviceRecord]) {
        match self.adapter.upsert_trusted_devices(devices) {
            Ok(true) => self.manager.notify_local_change(),
            Ok(false) => {}
            Err(err) => warn!("failed to record trusted Waystone devices: {err:#}"),
        }
    }
}

pub fn open_external_url(url: &str) -> id_client::Result<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(id_client::IdError::InvalidServerUrl(
            "only http/https external URLs are supported".into(),
        ));
    }
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(trimmed).status();
    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("cmd")
        .args(["/C", "start", "", trimmed])
        .status();
    #[cfg(all(unix, not(target_os = "macos")))]
    let status = std::process::Command::new("xdg-open").arg(trimmed).status();

    match status {
        Ok(exit) if exit.success() => Ok(()),
        Ok(exit) => Err(id_client::IdError::Transport(format!(
            "failed to launch system browser (exit status: {exit})"
        ))),
        Err(err) => Err(id_client::IdError::Transport(format!(
            "failed to launch system browser: {err}"
        ))),
    }
}

#[allow(dead_code)]
fn _pairing_json_placeholder() -> Value {
    json!({})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "waystone-account-test-{}-{}",
                std::process::id(),
                n
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn allow_no_keychain() {
        std::env::set_var("ID_CLIENT_NO_KEYCHAIN", "1");
    }

    #[test]
    fn pure_local_default_never_configures_server() {
        allow_no_keychain();
        let tmp = TestDir::new();
        let svc = WaystoneAccountService::start(tmp.path().to_path_buf()).expect("start");
        let st = svc.status();
        assert!(!st.configured);
        assert!(!st.signed_in);
        assert_eq!(st.app_id, WAYSTONE_APP_ID);
        assert_eq!(svc.stream_prefs().codec, "h264");
        assert_eq!(svc.stream_prefs().fps, 60);
    }

    #[test]
    fn merge_resolves_conflicts_deterministically_without_secrets() {
        let tmp = TestDir::new();
        let adapter = WaystoneSyncAdapter::new(tmp.path().to_path_buf());

        let local = json!({
            "schema": 1,
            "pairing": {
                "endpoint": "10.0.0.10:8443",
                "turn": "10.0.0.10:3478",
                "fingerprint": "aaaa",
                "updatedAtMs": 1000
            },
            "trustedDevices": {
                "dev-local": {
                    "id": "dev-local",
                    "name": "Local Mac",
                    "platform": "macos",
                    "role": "controller",
                    "publicKey": "1111",
                    "updatedAtMs": 1000
                }
            },
            "forwards": {
                "host-a": [{"id": "f1", "label": "SSH", "localPort": 2222, "remotePort": 22, "autoStart": true}]
            },
            "streamPrefs": {
                "codec": "h264",
                "width": 1920,
                "height": 1080,
                "fps": 60,
                "audio": true,
                "maxBitrateBps": 8000000,
                "updatedAtMs": 1000
            }
        });

        let remote = json!({
            "schema": 1,
            "pairing": {
                "endpoint": "home.example.net:8443",
                "turn": "home.example.net:3478",
                "fingerprint": "bbbb",
                "updatedAtMs": 2000
            },
            "trustedDevices": {
                "dev-host": {
                    "id": "dev-host",
                    "name": "Home Desktop",
                    "platform": "linux",
                    "role": "host",
                    "publicKey": "2222",
                    "updatedAtMs": 2000
                }
            },
            "forwards": {
                "host-b": [{"id": "f2", "label": "Web", "localPort": 8080, "remotePort": 80, "autoStart": false}]
            },
            "streamPrefs": {
                "codec": "h265",
                "width": 2560,
                "height": 1440,
                "fps": 120,
                "audio": false,
                "maxBitrateBps": 12000000,
                "updatedAtMs": 2500
            }
        });

        let merged = adapter.merge(&local, &remote, false).expect("merge");
        assert_eq!(merged["pairing"]["endpoint"], "home.example.net:8443");
        assert_eq!(merged["streamPrefs"]["codec"], "h265");
        assert_eq!(merged["streamPrefs"]["fps"], 120);
        assert!(merged["trustedDevices"]["dev-local"].is_object());
        assert!(merged["trustedDevices"]["dev-host"].is_object());
        assert!(merged["forwards"]["host-a"].is_array());
        assert!(merged["forwards"]["host-b"].is_array());

        let text = merged.to_string();
        assert!(!text.contains("privateKey"));
        assert!(!text.contains("signingKey"));
    }

    #[test]
    fn apply_remote_preserves_local_machine_name_and_triggers_callbacks() {
        let tmp = TestDir::new();
        let existing = DesktopConfig {
            endpoint: "old.example.net:8443".into(),
            turn: "old.example.net:3478".into(),
            fingerprint: "oldfp".into(),
            name: "Studio Mac (Keep Local)".into(),
            forwards: HashMap::new(),
            updated_at_ms: 100,
        };
        existing
            .save(&tmp.path().join("config.json"))
            .expect("save");

        let adapter = WaystoneSyncAdapter::new(tmp.path().to_path_buf());
        let cfg_flag = Arc::new(AtomicBool::new(false));
        let prefs_flag = Arc::new(AtomicBool::new(false));
        let cfg_clone = Arc::clone(&cfg_flag);
        let prefs_clone = Arc::clone(&prefs_flag);
        adapter.set_on_remote_applied(Arc::new(move |cfg_changed, prefs_changed| {
            cfg_clone.store(cfg_changed, Ordering::Release);
            prefs_clone.store(prefs_changed, Ordering::Release);
        }));

        let remote = json!({
            "schema": 1,
            "pairing": {
                "endpoint": "new.example.net:8443",
                "turn": "new.example.net:3478",
                "fingerprint": "newfp",
                "updatedAtMs": 500
            },
            "trustedDevices": {
                "host-1": {
                    "id": "host-1",
                    "name": "Gaming PC",
                    "platform": "windows",
                    "role": "host",
                    "publicKey": "abcdef",
                    "updatedAtMs": 500
                }
            },
            "forwards": {
                "host-1": [{"id": "f1", "label": "SSH", "localPort": 2222, "remotePort": 22, "autoStart": true}]
            },
            "streamPrefs": {
                "codec": "h265",
                "width": 1920,
                "height": 1080,
                "fps": 90,
                "audio": true,
                "maxBitrateBps": 16000000,
                "updatedAtMs": 500
            }
        });

        adapter.apply_remote(&remote, false).expect("apply_remote");
        assert!(cfg_flag.load(Ordering::Acquire));
        assert!(prefs_flag.load(Ordering::Acquire));

        let reloaded = DesktopConfig::load(&tmp.path().join("config.json")).expect("reload");
        assert_eq!(reloaded.endpoint, "new.example.net:8443");
        assert_eq!(reloaded.name, "Studio Mac (Keep Local)");
        assert_eq!(reloaded.forwards.get("host-1").map(|v| v.len()), Some(1));

        let prefs = StreamPreferences::load(&tmp.path().join("stream-prefs.json"));
        assert_eq!(prefs.codec, "h265");
        assert_eq!(prefs.fps, 90);
        assert_eq!(prefs.max_bitrate_bps, 16_000_000);
    }

    #[test]
    fn upsert_trusted_devices_is_idempotent_when_unchanged() {
        let tmp = TestDir::new();
        let adapter = WaystoneSyncAdapter::new(tmp.path().to_path_buf());
        let dev = TrustedDeviceRecord {
            id: "ctrl-1".into(),
            name: "Scout Book".into(),
            platform: "macos".into(),
            role: "controller".into(),
            public_key: "DEADBEEF".into(),
            updated_at_ms: 1000,
        };
        assert!(adapter
            .upsert_trusted_devices(std::slice::from_ref(&dev))
            .expect("first"));
        assert!(!adapter.upsert_trusted_devices(&[dev]).expect("second"));
    }

    #[test]
    fn deep_link_configures_server_and_disconnect_restores_local_mode() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        allow_no_keychain();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test health server");
        let addr = listener.local_addr().expect("local addr");
        let server_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = br#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        let tmp = TestDir::new();
        let svc = WaystoneAccountService::start(tmp.path().to_path_buf()).expect("start");
        let server_url = format!("http://{addr}");
        let deep_link = format!("waystone://account/connect?server={server_url}");
        let st = svc.handle_deep_link(&deep_link).expect("deep link");
        let _ = server_thread.join();

        assert!(st.configured);
        assert_eq!(st.server_url, server_url);

        let bad = svc.handle_deep_link("other://account/connect?server=https://id.example.test");
        assert!(bad.is_err());

        let reset = svc.disconnect_server().expect("disconnect");
        assert!(!reset.configured);
        assert!(reset.server_url.is_empty());
    }
}
