use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::error::Result;

fn deserialize_ts_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(String::new()),
        Value::String(s) => Ok(s),
        Value::Number(n) => Ok(n.to_string()),
        other => Ok(other.to_string()),
    }
}

/// Authenticated user summary returned by the ID server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    pub id: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub status: String,
}

/// Active device/session metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub created_at: String,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub last_seen_at: String,
    #[serde(default, alias = "isCurrent")]
    pub current: bool,
}

/// Pending RFC 8628 device authorization flow.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PendingDeviceFlow {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: String,
    #[serde(default)]
    pub qr_svg: String,
    #[serde(default)]
    pub expires_in: i64,
    #[serde(default)]
    pub interval: i64,
    #[serde(default)]
    pub expires_at: i64,
}

/// Ephemeral P-256 ECDH + AES-256-GCM envelope carrying the MVK.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SealedVaultEnvelope {
    #[serde(default)]
    pub v: i64,
    #[serde(default)]
    pub epk: String,
    #[serde(default)]
    pub iv: String,
    #[serde(default)]
    pub ct: String,
}

/// Vault key wrap descriptor stored on `/v1/vault/wraps` or `recovery/login`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SealedVaultKey {
    #[serde(default, alias = "id")]
    pub wrap_id: String,
    #[serde(default, alias = "kind")]
    pub wrap_type: String,
    #[serde(default, alias = "refId")]
    pub credential_id: String,
    #[serde(default)]
    pub prf_salt: String,
    #[serde(default)]
    pub ciphertext: String,
    #[serde(default)]
    pub iv: String,
    #[serde(default)]
    pub aad: String,
    #[serde(default)]
    pub wrapped_mvk: String,
    #[serde(default)]
    pub wrap_iv: String,
    #[serde(default)]
    pub kdf_params: Value,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub created_at: String,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub updated_at: String,
}

/// Encrypted or decrypted app config snapshot metadata tracked locally.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub ciphertext: String,
    #[serde(default)]
    pub iv: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub has_payload: bool,
    #[serde(default)]
    pub pending_sync: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            ciphertext: String::new(),
            iv: String::new(),
            updated_at: String::new(),
            payload: Value::Null,
            has_payload: false,
            pending_sync: false,
        }
    }
}

/// Encrypted remote config payload from `GET /v1/apps/:app/config/:ns`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConfigResponse {
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub ciphertext: String,
    #[serde(default)]
    pub iv: String,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub updated_at: String,
    #[serde(default)]
    pub exists: bool,
}

/// Response from `PUT /v1/apps/:app/config/:ns`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PutConfigResponse {
    #[serde(default)]
    pub revision: i64,
    #[serde(default, deserialize_with = "deserialize_ts_string")]
    pub updated_at: String,
}

/// Non-secret account state persisted in app storage.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountMeta {
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub sync_paused: bool,
    #[serde(default)]
    pub include_secrets: bool,
    #[serde(default)]
    pub user: Option<UserInfo>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub token_expires_at: i64,
    #[serde(default)]
    pub pending_device: Option<PendingDeviceFlow>,
    #[serde(default)]
    pub last_sync_at: String,
    #[serde(default)]
    pub last_error: String,
    #[serde(default)]
    pub snapshot: Snapshot,
    #[serde(default)]
    pub secondary_snapshots: BTreeMap<String, Snapshot>,
}

impl Default for AccountMeta {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            app_id: String::new(),
            namespace: "default".to_string(),
            device_id: String::new(),
            device_name: String::new(),
            sync_paused: false,
            include_secrets: false,
            user: None,
            session_id: String::new(),
            token_expires_at: 0,
            pending_device: None,
            last_sync_at: String::new(),
            last_error: String::new(),
            snapshot: Snapshot::default(),
            secondary_snapshots: BTreeMap::new(),
        }
    }
}

/// UI-facing Account & Sync status summary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub configured: bool,
    pub server_url: String,
    pub app_id: String,
    pub namespace: String,
    pub signed_in: bool,
    pub vault_unlocked: bool,
    pub vault_initialized: bool,
    pub sync_paused: bool,
    pub include_secrets: bool,
    pub syncing: bool,
    pub pending_sync: bool,
    pub revision: i64,
    #[serde(default)]
    pub secondary_revisions: BTreeMap<String, i64>,
    pub last_sync_at: String,
    pub last_error: String,
    pub device_id: String,
    pub device_name: String,
    pub user: Option<UserInfo>,
    pub pending_device: Option<PendingDeviceFlow>,
    pub sessions: Vec<SessionInfo>,
}

/// Authorization URL and state for external/custom-scheme OAuth PKCE flows (e.g. mobile ASWebAuthenticationSession).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PendingExternalOAuth {
    pub authorize_url: String,
    pub state: String,
    pub redirect_uri: String,
}

/// Token + user bundle returned by token/recovery endpoints.
#[derive(Debug, Clone, Default)]
pub struct TokenBundle {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub token_type: String,
    pub session_id: String,
    pub user: Option<UserInfo>,
}

/// App-specific payload exporter/importer/merger plugged into `IdManager`.
pub trait SyncAdapter: Send + Sync {
    /// Reads the current local plaintext config payload as a JSON `Value`.
    fn export_local(&self, include_secrets: bool) -> Result<Value>;

    /// Merges a decrypted remote JSON payload with the current local state on 409 conflict
    /// or initial hydration, returning the canonical merged payload to store/push.
    fn merge(&self, local: &Value, remote: &Value, include_secrets: bool) -> Result<Value>;

    /// Applies a decrypted remote JSON payload into local app storage.
    fn apply_remote(&self, payload: &Value, include_secrets: bool) -> Result<()>;
}
