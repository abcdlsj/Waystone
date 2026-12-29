use std::fs;
use std::net::IpAddr;
use std::path::PathBuf;

use url::Url;

use crate::error::{IdError, Result};

/// Normalizes an ID server base URL according to Songjian ID Protocol v1:
/// - `https://` for any non-loopback host
/// - `http://` allowed ONLY for loopback (`localhost`, `127.0.0.1`, `[::1]`)
/// - Rejects userinfo, query string, and fragment
/// - Strips trailing `/`
pub fn normalize_server_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IdError::InvalidServerUrl("empty server URL".into()));
    }

    let mut parsed = Url::parse(trimmed).map_err(|e| IdError::InvalidServerUrl(e.to_string()))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(IdError::InvalidServerUrl(
            "server URL must not contain credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(IdError::InvalidServerUrl(
            "server URL must not contain query or fragment".into(),
        ));
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| IdError::InvalidServerUrl("server URL missing host".into()))?;

    match parsed.scheme() {
        "https" => {}
        "http" => {
            if !is_loopback_host(host) {
                return Err(IdError::InvalidServerUrl(
                    "plain http:// is only allowed for loopback hosts".into(),
                ));
            }
        }
        other => {
            return Err(IdError::InvalidServerUrl(format!(
                "unsupported scheme '{other}'"
            )));
        }
    }

    let clean_path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&clean_path);

    let mut out = parsed.to_string();
    while out.ends_with('/') {
        out.pop();
    }
    Ok(out)
}

fn is_loopback_host(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.eq_ignore_ascii_case("localhost") {
        return true;
    }
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Resolves an explicit runtime server URL override from environment or `~/.config/account/url`.
/// Returns `Ok(None)` in pure-local default state or when `CI` is set.
pub fn resolve_default_server_url(app_id: &str) -> Option<String> {
    if std::env::var_os("CI").is_some_and(|v| !v.is_empty()) {
        return None;
    }

    let app_env = format!(
        "{}_ACCOUNT_URL",
        app_id.trim().to_ascii_uppercase().replace('-', "_")
    );
    for key in [app_env.as_str(), "ACCOUNT_URL"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                if let Ok(norm) = normalize_server_url(trimmed) {
                    return Some(norm);
                }
            }
        }
    }

    let config_path = user_account_url_file()?;
    let contents = fs::read_to_string(config_path).ok()?;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Ok(norm) = normalize_server_url(trimmed) {
            return Some(norm);
        }
        break;
    }
    None
}

fn user_account_url_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("account")
            .join("url"),
    )
}

/// Parses `<app>://account/connect?server=<url>` runtime activation deep links.
pub fn parse_connect_deep_link(raw: &str, expected_scheme: &str) -> Result<String> {
    let parsed = Url::parse(raw.trim()).map_err(|e| IdError::InvalidDeepLink(e.to_string()))?;

    let expected = expected_scheme.trim().to_ascii_lowercase();
    if parsed.scheme().to_ascii_lowercase() != expected {
        return Err(IdError::InvalidDeepLink(format!(
            "unexpected scheme '{}', expected '{expected}'",
            parsed.scheme()
        )));
    }

    let host = parsed.host_str().unwrap_or_default();
    let path = parsed.path().trim_matches('/');
    if !host.eq_ignore_ascii_case("account") || !path.eq_ignore_ascii_case("connect") {
        return Err(IdError::InvalidDeepLink(
            "expected '<app>://account/connect?server=...'".into(),
        ));
    }

    let server = parsed
        .query_pairs()
        .find(|(k, _)| k == "server")
        .map(|(_, v)| v.into_owned())
        .ok_or_else(|| IdError::InvalidDeepLink("missing 'server' query parameter".into()))?;

    normalize_server_url(&server)
}

/// Best-effort user-scoped (`HKCU`) Windows custom URL scheme registration.
/// Never requests UAC elevation and silently ignores errors on non-standard setups.
#[cfg(target_os = "windows")]
pub fn register_windows_url_scheme(scheme: &str, description: &str) {
    use std::process::Command;

    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let exe_str = exe_path.to_string_lossy();
    let key_base = format!(r"HKCU\Software\Classes\{scheme}");
    let open_cmd = format!("\"{exe_str}\" \"%1\"");

    let _ = Command::new("reg")
        .args(["add", &key_base, "/ve", "/d", description, "/f"])
        .status();
    let _ = Command::new("reg")
        .args(["add", &key_base, "/v", "URL Protocol", "/d", "", "/f"])
        .status();
    let _ = Command::new("reg")
        .args([
            "add",
            &format!(r"{key_base}\shell\open\command"),
            "/ve",
            "/d",
            &open_cmd,
            "/f",
        ])
        .status();
}

#[cfg(not(target_os = "windows"))]
pub fn register_windows_url_scheme(_scheme: &str, _description: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_server_url_enforces_scheme_and_clean_format() {
        assert_eq!(
            normalize_server_url("https://vault.example.test///").unwrap(),
            "https://vault.example.test"
        );
        assert_eq!(
            normalize_server_url("http://127.0.0.1:8787/").unwrap(),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            normalize_server_url("http://localhost:3000/id/").unwrap(),
            "http://localhost:3000/id"
        );
        assert!(normalize_server_url("http://vault.example.test").is_err());
        assert!(normalize_server_url("https://user:pass@vault.example.test").is_err());
        assert!(normalize_server_url("https://vault.example.test/?foo=bar").is_err());
    }

    #[test]
    fn parse_connect_deep_link_accepts_valid_and_rejects_bad_scheme() {
        let got = parse_connect_deep_link(
            "zoet://account/connect?server=https%3A%2F%2Fauth.example.test%2F",
            "zoet",
        )
        .unwrap();
        assert_eq!(got, "https://auth.example.test");
        assert!(parse_connect_deep_link(
            "beck://account/connect?server=https://auth.example.test",
            "zoet",
        )
        .is_err());
    }
}
