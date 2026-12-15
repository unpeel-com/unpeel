//! Logins that stick while site access rules are set.
//!
//! The pinned engine (0.34.0) refuses `--allowed-domains` together with every
//! form of persisted browser state — a profile, a CDP-attached browser, and
//! `--restore` — because any of them can replay a non-allowlisted origin
//! before containment is installed. So with site rules set, a Session's
//! browser is fresh, and before this module its logins vanished.
//!
//! Instead, Unpeel keeps a per-project-tree cookie jar itself and only ever
//! stores and replays cookies for hosts the allowlist permits, which is the
//! property the engine's refusal protects:
//!
//! - after each successful page-acting tool, `state save` dumps the browser's
//!   cookies (into a private directory; the file is read and deleted at once),
//!   which are filtered to allowed hosts and merged into the jar;
//! - when a Session's engine daemon is not running yet, the jar is replayed
//!   with `cookies set` commands fed to `batch` on stdin, so cookie values
//!   never appear in argv;
//! - the jar is AES-256-GCM encrypted with the same per-install key that
//!   encrypts the engine's own login state (`~/.unpeel/browser/state-key`).
//!
//! Cookies only: local storage is not kept. Every step is best-effort and
//! never fails the agent's tool call.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::browser_mcp::{self, BrowserOptions};

const JAR_FILE: &str = "site-logins.bin";
const LOCK_FILE: &str = "site-logins.lock";
const JAR_MAGIC: &[u8; 4] = b"UPJ1";
const MAX_COOKIES: usize = 3000;
const ENGINE_TIMEOUT_MS: u64 = 30_000;
const RESTORE_ATTEMPTS: usize = 3;

/// Tools after which the page may have gained or lost cookies.
const SAVE_AFTER: &[&str] = &[
    "browser_open",
    "browser_click",
    "browser_fill",
    "browser_type",
    "browser_press",
    "browser_wait",
    // A person may have signed in while they had control.
    "browser_request_takeover",
    // A code the person entered may have finished a sign-in.
    "browser_request_input",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct JarCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// Unix seconds; `<= 0` is a session cookie.
    pub expires: f64,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: Option<String>,
}

impl JarCookie {
    fn key(&self) -> (String, String, String) {
        (
            self.name.clone(),
            self.domain.to_ascii_lowercase(),
            self.path.clone(),
        )
    }

    fn host(&self) -> String {
        self.domain.trim_start_matches('.').to_ascii_lowercase()
    }

    fn expired(&self, now: f64) -> bool {
        self.expires > 0.0 && self.expires <= now
    }
}

/// Active jar for one MCP tool call.
pub(crate) struct SiteLogins {
    session_id: String,
    binary: PathBuf,
    state_dir: PathBuf,
    patterns: Vec<String>,
}

impl SiteLogins {
    /// The jar applies when browsing data is kept per project, site rules
    /// are set, and no provider-owned browser is configured. Never for
    /// `browser_close` (closing saves on its own) or unknown callers.
    pub(crate) fn for_caller(tool: &str) -> Option<Self> {
        if tool == "browser_close" {
            return None;
        }
        let session_id = browser_mcp::caller_session_id().ok()?;
        let options = browser_mcp::load_options();
        Self::for_session(&session_id, &options)
    }

    fn for_session(session_id: &str, options: &BrowserOptions) -> Option<Self> {
        let patterns = allowlist_patterns(&options.settings.allowed_domains);
        if patterns.is_empty() || browser_mcp::remote_cdp_configured() {
            return None;
        }
        let scope = options.project_scope(session_id)?;
        let binary = browser_mcp::resolve_engine_binary().ok()?;
        Some(Self {
            session_id: session_id.to_string(),
            binary,
            state_dir: scope.state_dir,
            patterns,
        })
    }

    /// Replay the jar into a browser that is about to start.
    pub(crate) fn restore_if_fresh(&self) {
        if browser_mcp::live_daemon_pid(&self.session_id).is_some() {
            return;
        }
        let Some(key) = jar_key() else { return };
        let now = unix_now();
        let cookies: Vec<JarCookie> = read_jar(&self.state_dir.join(JAR_FILE), &key)
            .into_iter()
            .filter(|cookie| !cookie.expired(now) && cookie_allowed(cookie, &self.patterns))
            .collect();
        if cookies.is_empty() {
            return;
        }
        let batch = restore_batch(&cookies);
        // A browser closed a moment ago may still be releasing its control
        // socket; starting a daemon then fails ("Daemon failed to start")
        // or races it. Wait for the old socket to go first.
        let socket = browser_mcp::engine_socket_path(&self.session_id);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while socket.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut result = Err(String::new());
        for attempt in 0..RESTORE_ATTEMPTS {
            if attempt > 0 {
                // A daemon reported as failed can still come up late. Give it
                // time to appear so the retry reuses it instead of starting
                // a second, orphaned one.
                let settle = std::time::Instant::now() + Duration::from_millis(1500);
                while browser_mcp::live_daemon_pid(&self.session_id).is_none()
                    && std::time::Instant::now() < settle
                {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            result = browser_mcp::exec_engine_input(
                &self.binary,
                &self.session_id,
                &["batch".to_string()],
                ENGINE_TIMEOUT_MS,
                Some(batch.clone().into_bytes()),
            );
            if result.is_ok() {
                break;
            }
        }
        browser_mcp::trace(&format!(
            "site-logins restore session={} cookies={} {}",
            self.session_id,
            cookies.len(),
            match &result {
                Ok(_) => "ok".to_string(),
                Err(error) => format!("failed: {}", browser_mcp::compact_one_line(error)),
            }
        ));
    }

    pub(crate) fn save_after(&self, tool: &str) {
        if SAVE_AFTER.contains(&tool) {
            save(
                &self.binary,
                &self.session_id,
                &self.state_dir,
                &self.patterns,
            );
        }
    }
}

/// Called by `close_session_browser` while the daemon is still alive, so a
/// login completed just before closing (or during a human takeover) is kept.
pub(crate) fn save_before_close(binary: &Path, session_id: &str, options: &BrowserOptions) {
    if let Some(logins) = SiteLogins::for_session(session_id, options) {
        save(binary, session_id, &logins.state_dir, &logins.patterns);
    }
}

fn save(binary: &Path, session_id: &str, state_dir: &Path, patterns: &[String]) {
    let Some(key) = jar_key() else { return };
    let Some(snapshot) = snapshot_cookies(binary, session_id, state_dir) else {
        return;
    };
    let now = unix_now();
    let snapshot: Vec<JarCookie> = snapshot
        .into_iter()
        .filter(|cookie| !cookie.expired(now) && cookie_allowed(cookie, patterns))
        .collect();
    let Ok(_lock) = lock_jar(state_dir) else {
        return;
    };
    let path = state_dir.join(JAR_FILE);
    let merged = merge_jar(read_jar(&path, &key), snapshot, now);
    if let Err(error) = write_jar(&path, &key, &merged) {
        browser_mcp::trace(&format!(
            "site-logins save session={session_id} failed: {}",
            browser_mcp::compact_one_line(&error)
        ));
    }
}

/// `state save` into a private directory; the engine writes the file with a
/// world-readable mode, so it is read and removed immediately.
fn snapshot_cookies(binary: &Path, session_id: &str, state_dir: &Path) -> Option<Vec<JarCookie>> {
    // Only snapshot a running browser: an engine command for a daemon that
    // is shutting down would start a new, empty one.
    let before = browser_mcp::live_daemon_pid(session_id)?;
    let dir = state_dir.join("tmp");
    ensure_private_dir(&dir).ok()?;
    let path = dir.join(format!(
        "snap-{}-{}.json",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let result = browser_mcp::exec_engine_input(
        &binary.to_path_buf(),
        session_id,
        &[
            "state".to_string(),
            "save".to_string(),
            path.to_string_lossy().into_owned(),
        ],
        ENGINE_TIMEOUT_MS,
        None,
    );
    let raw = fs::read(&path).ok();
    let _ = fs::remove_file(&path);
    if browser_mcp::live_daemon_pid(session_id) != Some(before) {
        // The daemon went away mid-call and the engine started another just
        // for this snapshot; it holds no logins, so drop it and its result.
        let _ = browser_mcp::exec_engine_input(
            &binary.to_path_buf(),
            session_id,
            &["close".to_string()],
            ENGINE_TIMEOUT_MS,
            None,
        );
        return None;
    }
    result.ok()?;
    let value: Value = serde_json::from_slice(&raw?).ok()?;
    Some(parse_state_cookies(&value))
}

pub(crate) fn parse_state_cookies(value: &Value) -> Vec<JarCookie> {
    value
        .get("cookies")
        .and_then(Value::as_array)
        .map(|cookies| {
            cookies
                .iter()
                .filter_map(|cookie| {
                    let name = cookie.get("name")?.as_str()?.to_string();
                    let domain = cookie.get("domain")?.as_str()?.to_string();
                    if name.is_empty() || domain.trim_start_matches('.').is_empty() {
                        return None;
                    }
                    Some(JarCookie {
                        name,
                        value: cookie.get("value")?.as_str()?.to_string(),
                        domain,
                        path: cookie
                            .get("path")
                            .and_then(Value::as_str)
                            .filter(|path| path.starts_with('/'))
                            .unwrap_or("/")
                            .to_string(),
                        expires: cookie
                            .get("expires")
                            .and_then(Value::as_f64)
                            .unwrap_or(-1.0),
                        http_only: cookie
                            .get("httpOnly")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        secure: cookie
                            .get("secure")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        same_site: cookie
                            .get("sameSite")
                            .and_then(Value::as_str)
                            .and_then(normalize_same_site),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_same_site(raw: &str) -> Option<String> {
    match raw.to_ascii_lowercase().as_str() {
        "strict" => Some("Strict".into()),
        "lax" => Some("Lax".into()),
        "none" => Some("None".into()),
        _ => None,
    }
}

/// The snapshot is authoritative for every host it mentions (a logout drops
/// that host's cookies); hosts it does not mention keep their jar entries,
/// so two Sessions of one project do not erase each other's logins.
pub(crate) fn merge_jar(old: Vec<JarCookie>, snapshot: Vec<JarCookie>, now: f64) -> Vec<JarCookie> {
    let snapshot_hosts: HashSet<String> = snapshot.iter().map(JarCookie::host).collect();
    let mut merged: Vec<JarCookie> = old
        .into_iter()
        .filter(|cookie| !cookie.expired(now) && !snapshot_hosts.contains(&cookie.host()))
        .collect();
    let mut seen: HashSet<(String, String, String)> = merged.iter().map(JarCookie::key).collect();
    for cookie in snapshot {
        if seen.insert(cookie.key()) {
            merged.push(cookie);
        }
    }
    if merged.len() > MAX_COOKIES {
        let excess = merged.len() - MAX_COOKIES;
        merged.drain(..excess);
    }
    merged
}

/// Comma/whitespace separated allowlist, as the engine reads it.
pub(crate) fn allowlist_patterns(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|entry| entry.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect()
}

pub(crate) fn host_allowed(host: &str, patterns: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    patterns
        .iter()
        .any(|pattern| match pattern.strip_prefix("*.") {
            Some(base) => host.ends_with(&format!(".{base}")),
            None => host == *pattern,
        })
}

/// A host-only cookie needs its host allowed. A domain cookie (`.d`) is also
/// sent to every subdomain of `d`, so it needs `d` itself or `*.d` allowed.
pub(crate) fn cookie_allowed(cookie: &JarCookie, patterns: &[String]) -> bool {
    let host = cookie.host();
    host_allowed(&host, patterns)
        || (cookie.domain.starts_with('.') && patterns.iter().any(|p| *p == format!("*.{host}")))
}

/// The JSON `batch` reads on stdin: one `cookies set` per cookie.
pub(crate) fn restore_batch(cookies: &[JarCookie]) -> String {
    let commands: Vec<Vec<String>> = cookies
        .iter()
        .map(|cookie| {
            let host = cookie.host();
            let mut argv = vec![
                "cookies".to_string(),
                "set".to_string(),
                cookie.name.clone(),
                cookie.value.clone(),
                "--url".to_string(),
                format!("https://{host}{}", cookie.path),
                "--path".to_string(),
                cookie.path.clone(),
            ];
            if cookie.domain.starts_with('.') {
                argv.push("--domain".to_string());
                argv.push(cookie.domain.to_ascii_lowercase());
            }
            if cookie.http_only {
                argv.push("--httpOnly".to_string());
            }
            if cookie.secure {
                argv.push("--secure".to_string());
            }
            if let Some(same_site) = &cookie.same_site {
                argv.push("--sameSite".to_string());
                argv.push(same_site.clone());
            }
            if cookie.expires > 0.0 {
                argv.push("--expires".to_string());
                argv.push((cookie.expires as i64).to_string());
            }
            argv
        })
        .collect();
    serde_json::to_string(&commands).unwrap_or_else(|_| "[]".into())
}

fn jar_key() -> Option<[u8; 32]> {
    decode_key(&browser_mcp::ensure_state_encryption_key()?)
}

fn decode_key(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim();
    if hex.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(key)
}

pub(crate) fn seal(key: &[u8; 32], cookies: &[JarCookie]) -> Result<Vec<u8>, String> {
    let plaintext = serde_json::to_vec(cookies).map_err(|e| e.to_string())?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let random = uuid::Uuid::new_v4();
    let nonce_bytes: [u8; 12] = random.as_bytes()[..12].try_into().map_err(|_| "nonce")?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_ref())
        .map_err(|_| "encryption failed".to_string())?;
    let mut out = Vec::with_capacity(4 + 12 + ciphertext.len());
    out.extend_from_slice(JAR_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub(crate) fn open_sealed(key: &[u8; 32], bytes: &[u8]) -> Option<Vec<JarCookie>> {
    if bytes.len() < 16 || &bytes[..4] != JAR_MAGIC {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&bytes[4..16]), &bytes[16..])
        .ok()?;
    serde_json::from_slice(&plaintext).ok()
}

fn read_jar(path: &Path, key: &[u8; 32]) -> Vec<JarCookie> {
    fs::read(path)
        .ok()
        .and_then(|bytes| open_sealed(key, &bytes))
        .unwrap_or_default()
}

fn write_jar(path: &Path, key: &[u8; 32], cookies: &[JarCookie]) -> Result<(), String> {
    let parent = path.parent().ok_or("jar has no parent")?;
    ensure_private_dir(parent)?;
    let sealed = seal(key, cookies)?;
    let tmp = parent.join(format!(".{JAR_FILE}.{}", std::process::id()));
    write_private(&tmp, &sealed)?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

struct JarLock(fs::File);

impl Drop for JarLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn lock_jar(state_dir: &Path) -> Result<JarLock, String> {
    use std::os::unix::io::AsRawFd;
    ensure_private_dir(state_dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir.join(LOCK_FILE))
        .map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(JarLock(file));
        }
        if std::time::Instant::now() >= deadline {
            return Err("site-login jar is busy".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, domain: &str, expires: f64) -> JarCookie {
        JarCookie {
            name: name.into(),
            value: format!("v-{name}"),
            domain: domain.into(),
            path: "/".into(),
            expires,
            http_only: true,
            secure: true,
            same_site: Some("Lax".into()),
        }
    }

    #[test]
    fn allowlist_matches_exact_hosts_and_wildcard_subdomains() {
        let patterns = allowlist_patterns("example.com, *.iana.org\nDocs.RS");
        assert!(host_allowed("example.com", &patterns));
        assert!(!host_allowed("www.example.com", &patterns));
        assert!(host_allowed("www.iana.org", &patterns));
        assert!(!host_allowed("iana.org", &patterns));
        assert!(!host_allowed("eviliana.org", &patterns));
        assert!(host_allowed("docs.rs", &patterns));
        assert!(!host_allowed("wikipedia.org", &patterns));
    }

    #[test]
    fn domain_cookies_need_their_base_or_its_wildcard() {
        let patterns = allowlist_patterns("*.google.com, example.com");
        assert!(cookie_allowed(&cookie("a", ".google.com", 0.0), &patterns));
        assert!(cookie_allowed(
            &cookie("b", "accounts.google.com", 0.0),
            &patterns
        ));
        assert!(!cookie_allowed(&cookie("c", "google.com", 0.0), &patterns));
        assert!(cookie_allowed(&cookie("d", ".example.com", 0.0), &patterns));
        assert!(!cookie_allowed(&cookie("e", ".evil.com", 0.0), &patterns));
    }

    #[test]
    fn merge_replaces_mentioned_hosts_and_keeps_others() {
        let old = vec![
            cookie("session", "a.com", 0.0),
            cookie("stale", "a.com", 0.0),
            cookie("other", "b.com", 0.0),
            cookie("gone", "c.com", 10.0),
        ];
        let snapshot = vec![cookie("session", "a.com", 0.0), cookie("new", "d.com", 0.0)];
        let merged = merge_jar(old, snapshot, 100.0);
        let names: Vec<&str> = merged.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["other", "session", "new"]);
    }

    #[test]
    fn jar_round_trips_sealed_and_rejects_the_wrong_key() {
        let key = decode_key(&"ab".repeat(32)).unwrap();
        let cookies = vec![cookie("a", ".example.com", 2_000_000_000.0)];
        let sealed = seal(&key, &cookies).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("v-a"));
        assert_eq!(open_sealed(&key, &sealed).unwrap(), cookies);
        let other = decode_key(&"cd".repeat(32)).unwrap();
        assert!(open_sealed(&other, &sealed).is_none());
        assert!(decode_key("short").is_none());
    }

    #[test]
    fn state_cookies_parse_and_restore_as_batch_commands() {
        let state = serde_json::json!({"cookies": [
            {"name": "x", "value": "1", "domain": "www.iana.org", "path": "/",
             "expires": 1797340922.0, "httpOnly": true, "secure": true},
            {"name": "w", "value": "9", "domain": ".example.com", "path": "/app",
             "expires": -1.0, "httpOnly": false, "secure": false, "sameSite": "Lax"},
            {"name": "", "value": "bad", "domain": "example.com"}
        ], "origins": []});
        let cookies = parse_state_cookies(&state);
        assert_eq!(cookies.len(), 2);
        let batch: Vec<Vec<String>> = serde_json::from_str(&restore_batch(&cookies)).unwrap();
        assert_eq!(
            batch[0],
            [
                "cookies",
                "set",
                "x",
                "1",
                "--url",
                "https://www.iana.org/",
                "--path",
                "/",
                "--httpOnly",
                "--secure",
                "--expires",
                "1797340922"
            ]
        );
        assert_eq!(
            batch[1],
            [
                "cookies",
                "set",
                "w",
                "9",
                "--url",
                "https://example.com/app",
                "--path",
                "/app",
                "--domain",
                ".example.com",
                "--sameSite",
                "Lax"
            ]
        );
    }
}
