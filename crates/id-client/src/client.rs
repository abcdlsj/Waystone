use std::time::Duration;

use serde_json::{json, Value};
use ureq::Agent;
use url::Url;

use crate::crypto::normalize_user_code;
use crate::error::{ApiError, ConflictError, IdError, Result};
use crate::types::{
    PendingDeviceFlow, PutConfigResponse, RemoteConfigResponse, SealedVaultEnvelope,
    SealedVaultKey, SessionInfo, TokenBundle, UserInfo,
};
use crate::url::normalize_server_url;

/// Device authorization poll result.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum DevicePollOutcome {
    Pending { retry_after_secs: Option<u64> },
    Denied,
    Expired,
    Approved(DevicePollApproved),
}

/// Payload returned when RFC 8628 device flow is approved.
#[derive(Debug, Clone, Default)]
pub struct DevicePollApproved {
    pub tokens: TokenBundle,
    pub sealed_vault_key: Option<SealedVaultEnvelope>,
    pub handoff_public_key: String,
    pub handoff_ciphertext: String,
    pub handoff_iv: String,
    pub handoff_aad: String,
}

/// Payload returned by `/v1/oauth/token`.
#[derive(Debug, Clone, Default)]
pub struct OAuthExchangeResult {
    pub tokens: TokenBundle,
    pub sealed_vault_key: Option<SealedVaultEnvelope>,
}

/// Payload returned by `/v1/auth/recovery/login`.
#[derive(Debug, Clone, Default)]
pub struct RecoveryLoginResult {
    pub tokens: TokenBundle,
    pub vault_wraps: Vec<SealedVaultKey>,
}

/// Stateless HTTP client for Songjian ID Protocol v1.
#[derive(Clone)]
pub struct IdHttpClient {
    agent: Agent,
    user_agent: String,
}

impl Default for IdHttpClient {
    fn default() -> Self {
        Self::new("id-client/0.1")
    }
}

impl IdHttpClient {
    pub fn new(user_agent: impl Into<String>) -> Self {
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .build();
        Self {
            agent: config.into(),
            user_agent: user_agent.into(),
        }
    }

    pub fn health(&self, server_url: &str) -> Result<()> {
        let base = normalize_server_url(server_url)?;
        let (status, body, retry_after) =
            self.request_raw("GET", &format!("{base}/health"), None, None)?;
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_authorize_url(
        server_url: &str,
        app_id: &str,
        device_id: &str,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
        device_name: &str,
        platform: &str,
        ecdh_pub: &str,
    ) -> Result<String> {
        let base = normalize_server_url(server_url)?;
        let mut parsed = Url::parse(&format!("{base}/authorize"))
            .map_err(|e| IdError::InvalidServerUrl(e.to_string()))?;
        {
            let mut qp = parsed.query_pairs_mut();
            qp.append_pair("response_type", "code");
            qp.append_pair("app_id", app_id);
            qp.append_pair("client_id", app_id);
            if !device_id.trim().is_empty() {
                qp.append_pair("device_id", device_id.trim());
            }
            qp.append_pair("redirect_uri", redirect_uri);
            qp.append_pair("state", state);
            qp.append_pair("code_challenge", code_challenge);
            qp.append_pair("code_challenge_method", "S256");
            qp.append_pair("scope", "profile vault sync");
            if !device_name.trim().is_empty() {
                qp.append_pair("device_name", device_name.trim());
            }
            if !platform.trim().is_empty() {
                qp.append_pair("platform", platform.trim());
            }
            if !ecdh_pub.trim().is_empty() {
                qp.append_pair("ecdh_pub", ecdh_pub.trim());
            }
        }
        Ok(parsed.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn exchange_oauth_code(
        &self,
        server_url: &str,
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
        device_name: &str,
        platform: &str,
    ) -> Result<OAuthExchangeResult> {
        let body = json!({
            "grantType": "authorization_code",
            "clientId": client_id,
            "code": code,
            "redirectUri": redirect_uri,
            "codeVerifier": code_verifier,
            "deviceName": device_name,
            "platform": platform,
        });
        let val = self.post_json(server_url, "/v1/oauth/token", None, &body)?;
        let tokens = parse_token_bundle(&val)?;
        let sealed_vault_key = val
            .get("sealedVaultKey")
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value::<SealedVaultEnvelope>(v.clone()).ok());
        Ok(OAuthExchangeResult {
            tokens,
            sealed_vault_key,
        })
    }

    pub fn refresh_token(&self, server_url: &str, refresh_token: &str) -> Result<TokenBundle> {
        let body = json!({
            "refreshToken": refresh_token,
        });
        let val = self.post_json(server_url, "/v1/auth/token/refresh", None, &body)?;
        parse_token_bundle(&val)
    }

    pub fn logout(&self, server_url: &str, access_token: &str, refresh_token: &str) -> Result<()> {
        let base = normalize_server_url(server_url)?;
        let payload = json!({ "refreshToken": refresh_token });
        let bytes = serde_json::to_vec(&payload)?;
        let token = (!access_token.trim().is_empty()).then_some(access_token);
        let (status, body, retry_after) = self.request_raw(
            "POST",
            &format!("{base}/v1/auth/logout"),
            token,
            Some(&bytes),
        )?;
        if status == 401 || (200..300).contains(&status) {
            return Ok(());
        }
        Err(parse_api_error(status, &body, retry_after))
    }

    pub fn start_device_flow(
        &self,
        server_url: &str,
        app_id: &str,
        device_id: &str,
        device_name: &str,
        platform: &str,
        ecdh_public_key: &str,
    ) -> Result<PendingDeviceFlow> {
        let mut body = json!({
            "appId": app_id,
            "deviceName": device_name,
            "platform": platform,
            "ecdhPub": ecdh_public_key,
            "ecdhPublicKey": ecdh_public_key,
        });
        if !device_id.trim().is_empty() {
            body["deviceId"] = Value::String(device_id.trim().to_string());
        }
        let val = self.post_json(server_url, "/v1/device/start", None, &body)?;
        let flow: PendingDeviceFlow = serde_json::from_value(val)?;
        Ok(flow)
    }

    pub fn poll_device_flow(
        &self,
        server_url: &str,
        device_code: &str,
        user_code: &str,
    ) -> Result<DevicePollOutcome> {
        let base = normalize_server_url(server_url)?;
        let payload = json!({
            "deviceCode": device_code,
            "userCode": normalize_user_code(user_code),
        });
        let bytes = serde_json::to_vec(&payload)?;
        let (status, body, retry_after) = self.request_raw(
            "POST",
            &format!("{base}/v1/device/poll"),
            None,
            Some(&bytes),
        )?;

        if status == 202 {
            return Ok(DevicePollOutcome::Pending {
                retry_after_secs: retry_after,
            });
        }
        if status == 403 {
            return Ok(DevicePollOutcome::Denied);
        }
        if status == 410 {
            return Ok(DevicePollOutcome::Expired);
        }
        if !(200..300).contains(&status) {
            let api_err = parse_api_error_struct(status, &body, retry_after);
            let code_lower = api_err.code.to_ascii_lowercase();
            let msg_lower = api_err.message.to_ascii_lowercase();
            if code_lower == "authorization_pending" || code_lower == "slow_down" {
                return Ok(DevicePollOutcome::Pending {
                    retry_after_secs: retry_after,
                });
            }
            if code_lower == "access_denied" {
                return Ok(DevicePollOutcome::Denied);
            }
            if code_lower == "expired_token" || msg_lower.contains("expired") {
                return Ok(DevicePollOutcome::Expired);
            }
            return Err(IdError::Api(api_err));
        }

        let val: Value = serde_json::from_str(&body)?;
        let flow_status = val
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if flow_status == "pending" {
            return Ok(DevicePollOutcome::Pending {
                retry_after_secs: retry_after,
            });
        }
        if flow_status == "denied" {
            return Ok(DevicePollOutcome::Denied);
        }
        if flow_status == "expired" {
            return Ok(DevicePollOutcome::Expired);
        }

        let tokens = parse_token_bundle(&val)?;
        let sealed_vault_key = val
            .get("sealedVaultKey")
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::from_value::<SealedVaultEnvelope>(v.clone()).ok());
        let handoff = val.get("handoff").unwrap_or(&val);
        let handoff_public_key = sealed_vault_key
            .as_ref()
            .map(|s| s.epk.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                first_non_empty_str(
                    handoff,
                    &[
                        "ecdhPublicKey",
                        "senderPublicKey",
                        "publicKey",
                        "handoffPublicKey",
                    ],
                )
            });
        let handoff_ciphertext = sealed_vault_key
            .as_ref()
            .map(|s| s.ct.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                first_non_empty_str(handoff, &["ciphertext", "wrappedMvk", "handoffCiphertext"])
            });
        let handoff_iv = sealed_vault_key
            .as_ref()
            .map(|s| s.iv.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| first_non_empty_str(handoff, &["iv", "wrapIv", "handoffIv"]));
        let handoff_aad = first_non_empty_str(handoff, &["aad", "handoffAad"]);

        Ok(DevicePollOutcome::Approved(DevicePollApproved {
            tokens,
            sealed_vault_key,
            handoff_public_key,
            handoff_ciphertext,
            handoff_iv,
            handoff_aad,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recovery_login(
        &self,
        server_url: &str,
        app_id: &str,
        device_id: &str,
        handle_or_email: &str,
        auth_verifier_b64: &str,
        device_name: &str,
        platform: &str,
    ) -> Result<RecoveryLoginResult> {
        let mut payload = json!({
            "appId": app_id,
            "authVerifier": auth_verifier_b64,
            "deviceName": device_name,
            "platform": platform,
        });
        if !device_id.trim().is_empty() {
            payload["deviceId"] = Value::String(device_id.trim().to_string());
        }
        let id_str = handle_or_email.trim();
        if !id_str.is_empty() {
            payload["email"] = Value::String(id_str.to_string());
            payload["handle"] = Value::String(id_str.to_string());
        }
        let val = self.post_json(server_url, "/v1/auth/recovery/login", None, &payload)?;
        let tokens = parse_token_bundle(&val)?;
        let vault_wraps = val
            .get("vaultWraps")
            .and_then(|v| serde_json::from_value::<Vec<SealedVaultKey>>(v.clone()).ok())
            .unwrap_or_default();
        Ok(RecoveryLoginResult {
            tokens,
            vault_wraps,
        })
    }

    pub fn get_me(
        &self,
        server_url: &str,
        access_token: &str,
    ) -> Result<(UserInfo, Vec<SessionInfo>, Vec<SealedVaultKey>)> {
        let val = self.get_json(server_url, "/v1/auth/me", Some(access_token))?;
        let user: UserInfo = if let Some(u) = val.get("user") {
            serde_json::from_value(u.clone())?
        } else {
            serde_json::from_value(val.clone())?
        };
        let current_sid = first_non_empty_str(&val, &["currentSessionId", "sessionId"]);
        let mut sessions: Vec<SessionInfo> = if let Some(s) = val.get("sessions") {
            serde_json::from_value(s.clone())?
        } else {
            Vec::new()
        };
        if !current_sid.is_empty() {
            for s in &mut sessions {
                if s.id == current_sid {
                    s.current = true;
                }
            }
        }
        let wraps: Vec<SealedVaultKey> = val
            .get("vaultWraps")
            .and_then(|w| serde_json::from_value(w.clone()).ok())
            .unwrap_or_default();
        Ok((user, sessions, wraps))
    }

    pub fn revoke_session(
        &self,
        server_url: &str,
        access_token: &str,
        session_id: &str,
    ) -> Result<()> {
        let base = normalize_server_url(server_url)?;
        let url = format!("{base}/v1/sessions/{}", urlencoding_segment(session_id));
        let (status, body, retry_after) =
            self.request_raw("DELETE", &url, Some(access_token), None)?;
        if status == 401 {
            return Err(IdError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        Ok(())
    }

    pub fn list_vault_wraps(
        &self,
        server_url: &str,
        access_token: &str,
    ) -> Result<Vec<SealedVaultKey>> {
        let val = self.get_json(server_url, "/v1/vault/wraps", Some(access_token))?;
        let top_prf_salt = first_non_empty_str(&val, &["prfSalt"]);
        let mut wraps: Vec<SealedVaultKey> = if val.is_array() {
            serde_json::from_value(val)?
        } else if let Some(w) = val.get("wraps").or_else(|| val.get("vaultWraps")) {
            serde_json::from_value(w.clone())?
        } else {
            Vec::new()
        };
        for wrap in &mut wraps {
            if wrap.prf_salt.trim().is_empty() {
                if let Some(s) = wrap.kdf_params.get("prfSalt").and_then(Value::as_str) {
                    wrap.prf_salt = s.to_string();
                } else if !top_prf_salt.is_empty() {
                    wrap.prf_salt = top_prf_salt.clone();
                }
            }
        }
        Ok(wraps)
    }

    pub fn get_app_config(
        &self,
        server_url: &str,
        access_token: &str,
        app_id: &str,
        namespace: &str,
    ) -> Result<RemoteConfigResponse> {
        let base = normalize_server_url(server_url)?;
        let ns = if namespace.trim().is_empty() {
            "default"
        } else {
            namespace.trim()
        };
        let url = format!(
            "{base}/v1/apps/{}/config/{}",
            urlencoding_segment(app_id.trim()),
            urlencoding_segment(ns)
        );
        let (status, body, retry_after) =
            self.request_raw("GET", &url, Some(access_token), None)?;
        if status == 401 {
            return Err(IdError::Unauthorized);
        }
        if status == 404 {
            return Ok(RemoteConfigResponse {
                exists: false,
                ..Default::default()
            });
        }
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        let val: Value = serde_json::from_str(&body)?;
        let mut resp = if let Some(snap) = val.get("snapshot").filter(|s| s.is_object()) {
            serde_json::from_value::<RemoteConfigResponse>(snap.clone())?
        } else {
            serde_json::from_value::<RemoteConfigResponse>(val.clone())?
        };
        resp.exists = resp.revision > 0 && !resp.ciphertext.is_empty();
        Ok(resp)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn put_app_config(
        &self,
        server_url: &str,
        access_token: &str,
        app_id: &str,
        namespace: &str,
        base_revision: i64,
        ciphertext: &str,
        iv: &str,
        content_hash: &str,
        device_name: &str,
    ) -> Result<PutConfigResponse> {
        let base = normalize_server_url(server_url)?;
        let ns = if namespace.trim().is_empty() {
            "default"
        } else {
            namespace.trim()
        };
        let url = format!(
            "{base}/v1/apps/{}/config/{}",
            urlencoding_segment(app_id.trim()),
            urlencoding_segment(ns)
        );
        let mut payload = json!({
            "baseRevision": base_revision,
            "ciphertext": ciphertext,
            "iv": iv,
            "contentHash": content_hash,
        });
        if !device_name.trim().is_empty() {
            payload["deviceName"] = Value::String(device_name.trim().to_string());
        }
        let bytes = serde_json::to_vec(&payload)?;
        let (status, body, retry_after) =
            self.request_raw("PUT", &url, Some(access_token), Some(&bytes))?;
        if status == 401 {
            return Err(IdError::Unauthorized);
        }
        if status == 409 {
            return Err(IdError::Conflict(parse_conflict_error(&body)));
        }
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        Ok(serde_json::from_str(&body)?)
    }

    fn get_json(&self, server_url: &str, path: &str, access_token: Option<&str>) -> Result<Value> {
        let base = normalize_server_url(server_url)?;
        let (status, body, retry_after) =
            self.request_raw("GET", &format!("{base}{path}"), access_token, None)?;
        if status == 401 {
            return Err(IdError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&body)?)
    }

    fn post_json(
        &self,
        server_url: &str,
        path: &str,
        access_token: Option<&str>,
        payload: &Value,
    ) -> Result<Value> {
        let base = normalize_server_url(server_url)?;
        let bytes = serde_json::to_vec(payload)?;
        let (status, body, retry_after) =
            self.request_raw("POST", &format!("{base}{path}"), access_token, Some(&bytes))?;
        if status == 401 {
            return Err(IdError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(parse_api_error(status, &body, retry_after));
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&body)?)
    }

    fn request_raw(
        &self,
        method: &str,
        url: &str,
        access_token: Option<&str>,
        json_body: Option<&[u8]>,
    ) -> Result<(u16, String, Option<u64>)> {
        let mut resp = match method {
            "GET" => {
                let mut req = self.agent.get(url).header("User-Agent", &self.user_agent);
                if let Some(tok) = access_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.call()
            }
            "DELETE" => {
                let mut req = self
                    .agent
                    .delete(url)
                    .header("User-Agent", &self.user_agent);
                if let Some(tok) = access_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.call()
            }
            "POST" => {
                let mut req = self
                    .agent
                    .post(url)
                    .header("User-Agent", &self.user_agent)
                    .header("Content-Type", "application/json");
                if let Some(tok) = access_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.send(json_body.unwrap_or(&[]))
            }
            "PUT" => {
                let mut req = self
                    .agent
                    .put(url)
                    .header("User-Agent", &self.user_agent)
                    .header("Content-Type", "application/json");
                if let Some(tok) = access_token {
                    req = req.header("Authorization", &format!("Bearer {tok}"));
                }
                req.send(json_body.unwrap_or(&[]))
            }
            other => {
                return Err(IdError::Transport(format!("unsupported method {other}")));
            }
        }
        .map_err(|e| IdError::Transport(e.to_string()))?;

        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| IdError::Transport(format!("failed reading response body: {e}")))?;

        Ok((status, body, retry_after))
    }
}

fn parse_token_bundle(val: &Value) -> Result<TokenBundle> {
    let access_token = first_non_empty_str(val, &["accessToken", "access_token"]);
    let refresh_token = first_non_empty_str(val, &["refreshToken", "refresh_token"]);
    let mut expires_in = val
        .get("expiresIn")
        .or_else(|| val.get("expires_in"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if expires_in <= 0 {
        if let Some(exp_at) = val.get("accessTokenExpiresAt").and_then(Value::as_i64) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
                .unwrap_or(0);
            expires_in = (exp_at - now).max(60);
        } else {
            expires_in = 900;
        }
    }
    let token_type = first_non_empty_str(val, &["tokenType", "token_type"]);
    let mut session_id = first_non_empty_str(val, &["sessionId", "session_id"]);
    if session_id.is_empty() {
        if let Some(sess) = val.get("session") {
            session_id = first_non_empty_str(sess, &["id"]);
        }
    }
    let user = val
        .get("user")
        .and_then(|u| serde_json::from_value::<UserInfo>(u.clone()).ok());

    Ok(TokenBundle {
        access_token,
        refresh_token,
        expires_in,
        token_type,
        session_id,
        user,
    })
}

fn first_non_empty_str(val: &Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(s) = val.get(*key).and_then(Value::as_str) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn json_ts_to_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_conflict_error(body: &str) -> ConflictError {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        let target = val.get("latest").filter(|v| v.is_object()).unwrap_or(&val);
        let latest_revision = target
            .get("latestRevision")
            .or_else(|| target.get("revision"))
            .or_else(|| val.get("revision"))
            .and_then(Value::as_i64);
        let latest_ciphertext = target
            .get("latestCiphertext")
            .or_else(|| target.get("ciphertext"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let latest_iv = target
            .get("latestIv")
            .or_else(|| target.get("iv"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let latest_updated_at = target
            .get("latestUpdatedAt")
            .or_else(|| target.get("updatedAt"))
            .and_then(json_ts_to_string);
        if latest_revision.is_some() || latest_ciphertext.is_some() {
            return ConflictError {
                latest_revision,
                latest_ciphertext,
                latest_iv,
                latest_updated_at,
            };
        }
    }
    ConflictError {
        latest_revision: None,
        latest_ciphertext: None,
        latest_iv: None,
        latest_updated_at: None,
    }
}

fn parse_api_error_struct(status: u16, body: &str, retry_after: Option<u64>) -> ApiError {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        let err_obj = val.get("error").unwrap_or(&val);
        let code = first_non_empty_str(err_obj, &["code", "error"]);
        let message = first_non_empty_str(
            err_obj,
            &["message", "error_description", "errorDescription", "detail"],
        );
        if !code.is_empty() || !message.is_empty() {
            return ApiError {
                status,
                code,
                message: if message.is_empty() {
                    body.trim().to_string()
                } else {
                    message
                },
                retry_after_seconds: retry_after,
            };
        }
    }
    ApiError {
        status,
        code: String::new(),
        message: body.trim().to_string(),
        retry_after_seconds: retry_after,
    }
}

fn parse_api_error(status: u16, body: &str, retry_after: Option<u64>) -> IdError {
    if status == 401 {
        return IdError::Unauthorized;
    }
    IdError::Api(parse_api_error_struct(status, body, retry_after))
}

fn urlencoding_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}
