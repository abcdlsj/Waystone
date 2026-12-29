use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::Mutex;

use zeroize::Zeroize;

use crate::error::{IdError, Result};

/// Abstraction over secret persistence (refresh token, access token, MVK).
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}

/// In-memory secret store for tests.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    values: Mutex<BTreeMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let guard = self
            .values
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        Ok(guard.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        let mut guard = self
            .values
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        guard.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        let mut guard = self
            .values
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        if let Some(mut old) = guard.remove(key) {
            old.zeroize();
        }
        Ok(())
    }
}

/// Checks whether the OS keychain is explicitly disabled or unavailable.
/// Never touches Keychain Services if `/usr/bin/security default-keychain` fails
/// (e.g., under an isolated test `HOME` or headless CI runner).
pub fn os_keychain_available(app_id: &str) -> bool {
    if env_disables_keychain(app_id) {
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/security")
            .arg("default-keychain")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

fn env_disables_keychain(app_id: &str) -> bool {
    let app_var = format!(
        "{}_NO_KEYCHAIN",
        app_id.trim().to_ascii_uppercase().replace('-', "_")
    );
    for key in ["ID_CLIENT_NO_KEYCHAIN", "NO_KEYCHAIN", app_var.as_str()] {
        if let Ok(val) = std::env::var(key) {
            let v = val.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "1" | "true" | "yes" | "on") {
                return true;
            }
        }
    }
    false
}

/// Stores secrets in macOS Keychain when available (never touching it if unavailable
/// or disabled), and otherwise falls back to a `0600` JSON file `.id-secrets.json`.
pub struct HybridSecretStore {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    service: String,
    fallback_path: PathBuf,
    use_keychain: bool,
    file_lock: Mutex<()>,
}

impl HybridSecretStore {
    pub fn new(app_id: &str, data_dir: &Path) -> Self {
        let clean_app = app_id.trim().to_ascii_lowercase();
        let service = format!("abcdlsj.id.{clean_app}");
        let fallback_path = data_dir.join(".id-secrets.json");
        let use_keychain = os_keychain_available(&clean_app);
        Self {
            service,
            fallback_path,
            use_keychain,
            file_lock: Mutex::new(()),
        }
    }

    pub fn is_using_keychain(&self) -> bool {
        self.use_keychain
    }

    fn read_fallback_map(&self) -> Result<BTreeMap<String, String>> {
        match fs::read_to_string(&self.fallback_path) {
            Ok(raw) if !raw.trim().is_empty() => Ok(serde_json::from_str(&raw)?),
            Ok(_) => Ok(BTreeMap::new()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(IdError::Storage(format!(
                "failed to read {}: {e}",
                self.fallback_path.display()
            ))),
        }
    }

    fn write_fallback_map(&self, map: &BTreeMap<String, String>) -> Result<()> {
        if let Some(parent) = self.fallback_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                IdError::Storage(format!(
                    "failed to create secret dir {}: {e}",
                    parent.display()
                ))
            })?;
        }
        let encoded = serde_json::to_string_pretty(map)?;
        write_private_file(&self.fallback_path, encoded.as_bytes())
    }
}

impl SecretStore for HybridSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        if self.use_keychain {
            #[cfg(target_os = "macos")]
            {
                if let Some(val) = macos_keychain_get(&self.service, key)? {
                    return Ok(Some(val));
                }
            }
        }
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        let map = self.read_fallback_map()?;
        Ok(map.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        if self.use_keychain {
            #[cfg(target_os = "macos")]
            {
                if macos_keychain_set(&self.service, key, value).is_ok() {
                    return Ok(());
                }
            }
        }
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        let mut map = self.read_fallback_map()?;
        map.insert(key.to_string(), value.to_string());
        self.write_fallback_map(&map)
    }

    fn delete(&self, key: &str) -> Result<()> {
        if self.use_keychain {
            #[cfg(target_os = "macos")]
            {
                let _ = macos_keychain_delete(&self.service, key);
            }
        }
        let _guard = self
            .file_lock
            .lock()
            .map_err(|_| IdError::Storage("secret lock poisoned".into()))?;
        let mut map = self.read_fallback_map()?;
        if let Some(mut old) = map.remove(key) {
            old.zeroize();
            if map.is_empty() {
                let _ = fs::remove_file(&self.fallback_path);
            } else {
                self.write_fallback_map(&map)?;
            }
        }
        Ok(())
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| IdError::Storage(format!("failed to create {}: {e}", tmp.display())))?;
        f.write_all(bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| IdError::Storage(format!("failed to write {}: {e}", tmp.display())))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp, bytes)
            .map_err(|e| IdError::Storage(format!("failed to write {}: {e}", tmp.display())))?;
    }
    fs::rename(&tmp, path)
        .map_err(|e| IdError::Storage(format!("failed to rename {}: {e}", path.display())))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn sanitize_keychain_token(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn macos_keychain_get(service: &str, account: &str) -> Result<Option<String>> {
    let svc = sanitize_keychain_token(service);
    let acct = sanitize_keychain_token(account);
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-a", &acct, "-s", &svc, "-w"])
        .output()
        .map_err(|e| IdError::Storage(format!("security find-generic-password failed: {e}")))?;

    if !output.status.success() {
        return Ok(None);
    }
    let val = String::from_utf8_lossy(&output.stdout)
        .trim_end_matches('\n')
        .to_string();
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

#[cfg(target_os = "macos")]
fn macos_keychain_set(service: &str, account: &str, value: &str) -> Result<()> {
    let svc = sanitize_keychain_token(service);
    let acct = sanitize_keychain_token(account);
    let mut hex = String::with_capacity(value.len() * 2);
    for b in value.as_bytes() {
        hex.push_str(&format!("{b:02x}"));
    }

    // Pass command via `-i` stdin so the secret never appears on argv/ps.
    let cmd_line = format!("add-generic-password -U -a {acct} -s {svc} -X {hex}\n");
    hex.zeroize();

    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| IdError::Storage(format!("failed to spawn security -i: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cmd_line.as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|e| IdError::Storage(format!("security -i failed: {e}")))?;
    if !output.status.success() {
        return Err(IdError::Storage(format!(
            "keychain write failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_keychain_delete(service: &str, account: &str) -> Result<()> {
    let svc = sanitize_keychain_token(service);
    let acct = sanitize_keychain_token(account);
    let _ = Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-a", &acct, "-s", &svc])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_store_uses_private_fallback_when_no_keychain_env_set() {
        let dir = std::env::temp_dir().join(format!("id-client-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        std::env::set_var("ID_CLIENT_NO_KEYCHAIN", "1");
        let store = HybridSecretStore::new("zoet-test", &dir);
        assert!(!store.is_using_keychain());

        store.set("mvk", "secret-mvk-123").unwrap();
        assert_eq!(store.get("mvk").unwrap().as_deref(), Some("secret-mvk-123"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = fs::metadata(dir.join(".id-secrets.json")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        store.delete("mvk").unwrap();
        assert_eq!(store.get("mvk").unwrap(), None);
        std::env::remove_var("ID_CLIENT_NO_KEYCHAIN");
        let _ = fs::remove_dir_all(&dir);
    }
}
