//! Endpoint metadata may live in the private settings directory. Keys live
//! only in memory or the user's OS credential store, scoped to the full URL.
use super::{Provider, config, endpoint};
use crate::{journal, native::Adapter};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, sync::OnceLock};
use zeroize::Zeroizing;

#[derive(Debug)]
pub struct NoCatalog;
impl std::fmt::Display for NoCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This server does not list models.")
    }
}
impl std::error::Error for NoCatalog {}

pub type Secret = Zeroizing<Vec<u8>>;

pub(super) struct ApiKey {
    token: OnceLock<Secret>,
    saved: bool,
    account: String,
}

pub const PROVIDERS: &[(&str, &str, &str)] = &[
    ("openai", "OpenAI", "https://api.openai.com/v1"),
    ("anthropic", "Anthropic", "https://api.anthropic.com/v1"),
    (
        "gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
    ("openrouter", "OpenRouter", "https://openrouter.ai/api/v1"),
];

pub fn normalize(raw: &str) -> Result<String> {
    ensure!(
        raw.len() <= 2048 && !raw.chars().any(char::is_whitespace),
        "Invalid API root."
    );
    let url = endpoint(raw)?;
    let base = url.as_str().trim_end_matches('/');
    ensure!(
        !["/chat/completions", "/models", "/responses", "/messages"]
            .iter()
            .any(|path| base.ends_with(path)),
        "Enter the API root, including /v1 if required."
    );
    Ok(base.to_owned())
}

pub fn valid_model(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id.chars().all(|c| c.is_ascii_graphic())
        && Adapter::from_model(id).is_none()
        && !id.starts_with(['-', '@'])
}

pub fn validate(key: &[u8]) -> Result<&str> {
    ensure!(
        !key.is_empty() && key.len() <= 4096 && key.iter().all(u8::is_ascii_graphic),
        "Enter a single API key with no spaces."
    );
    Ok(std::str::from_utf8(key)?)
}

pub(super) fn account(base: &str) -> String {
    format!("{:x}", Sha256::digest(base))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Saved {
    active: Option<String>,
    pub servers: Vec<String>,
}

impl Saved {
    fn load_from(dir: &Path) -> Result<Self> {
        let path = dir.join("connections");
        ensure!(!path.is_symlink(), "Settings links are not allowed.");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        journal::ensure_private(dir, false)?;
        let record: Self = serde_json::from_slice(&journal::read_bounded(&path, 65536)?)
            .context("Invalid saved connections")?;
        ensure!(record.servers.len() <= 24, "Too many saved connections.");
        let mut seen = std::collections::HashSet::with_capacity(record.servers.len());
        for base in &record.servers {
            ensure!(&normalize(base)? == base, "Invalid saved API root.");
            ensure!(seen.insert(base.as_str()), "Duplicate saved connection.");
        }
        ensure!(
            record
                .active
                .as_ref()
                .is_none_or(|a| record.servers.contains(a)),
            "Invalid active API root."
        );
        Ok(record)
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&journal::private_dir()?)
    }

    fn update(&mut self, base: &str, key: Option<&[u8]>) -> Result<()> {
        let dir = journal::private_dir()?;
        journal::ensure_private(&dir, true)?;
        let path = dir.join("connections");
        ensure!(!path.is_symlink(), "Settings links are not allowed.");
        self.servers.retain(|s| s != base);
        if let Some(key) = key {
            ensure!(
                self.servers.len() < 24,
                "Remove an unused connection first with /disconnect."
            );
            store::save(&account(base), key)?;
            self.servers.push(base.to_owned());
            self.active = Some(base.to_owned());
        } else {
            store::remove(&account(base))?;
            if self.active.as_deref() == Some(base) {
                self.active = None;
            }
        }
        journal::write_private(&path, self)
    }
}

impl Provider {
    pub fn restore_connection(&mut self) -> Result<()> {
        // Shell configuration always wins as a unit. Never combine a saved
        // credential with an environment endpoint, or vice versa.
        if super::setting("TOTEMCLI_BASE_URL").is_none()
            && super::setting("TOTEMCLI_API_KEY").is_none()
            && let Some(base) = Saved::load()?.active
        {
            self.base = base;
            self.connection = Some(ApiKey {
                token: OnceLock::new(),
                saved: true,
                account: account(&self.base),
            });
        }
        Ok(())
    }

    pub fn connected(&self) -> bool {
        self.connection.is_some()
    }

    pub fn connect(base: String, key: Option<Secret>) -> Result<Self> {
        let mut candidate = Self::new()?;
        candidate.base = normalize(&base)?;
        let entry = OnceLock::new();
        let saved = key.is_none();
        if let Some(key) = key {
            validate(&key)?;
            let _ = entry.set(key);
        }
        candidate.connection = Some(ApiKey {
            token: entry,
            saved,
            account: account(&candidate.base),
        });
        Ok(candidate)
    }

    pub(super) fn scope_credential(&mut self, name: String) {
        if let Some(api) = &mut self.connection {
            api.account = name;
        }
    }

    pub(crate) fn token(&self) -> Result<&str> {
        let api = self.connection.as_ref().context("Use /connect first.")?;
        let key = &api.token;
        if key.get().is_none() {
            let saved = store::load(&api.account)
                .context("Unable to retrieve the saved API key. Use /connect to sign in again.")?;
            let _ = key.set(saved);
        }
        validate(key.get().unwrap())
    }

    pub async fn discover(&self) -> Result<Vec<String>> {
        // The OpenRouter catalog is public. Check the current key separately.
        if self.base == PROVIDERS[3].2 {
            self.request(&format!("{}/key", self.base), "TOTEMCLI_API_KEY", None)
                .await?;
        }
        self.models().await
    }

    pub fn remember_connection(&mut self) -> Result<()> {
        Saved::load()?.update(&self.base, Some(self.token()?.as_bytes()))?;
        self.connection.as_mut().unwrap().saved = true;
        Ok(())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        ensure!(
            self.connected(),
            "No active API connection. Environment settings are managed in your shell."
        );
        let base = config("TOTEMCLI_BASE_URL").unwrap_or_else(|| super::DEFAULT_BASE.into());
        let base = endpoint(&base)?.as_str().trim_end_matches('/').to_owned();
        if self.connection.as_ref().is_some_and(|c| c.saved) {
            let mut saved = Saved::load()?;
            if saved.servers.contains(&self.base) {
                saved.update(&self.base, None)?;
            }
        }
        self.connection = None;
        self.base = base;
        Ok(())
    }

    pub fn adopt(&mut self, other: Self) {
        self.base = other.base;
        self.connection = other.connection;
        self.http = other.http;
    }
}

pub fn store_name() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("macOS Keychain")
    } else if cfg!(target_os = "linux") && Path::new("/usr/bin/secret-tool").is_file() {
        Some("Secret Service")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
pub(super) mod store {
    use super::*;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    const SERVICE: &str = "TotemCLI API";
    pub fn save(account: &str, key: &[u8]) -> Result<()> {
        // Avoid an indefinite system dialog on machines with no login keychain.
        security_framework::os::macos::keychain::SecKeychain::default()
            .context("No login keychain available.")?;
        Ok(set_generic_password(SERVICE, account, key)?)
    }
    pub fn load(account: &str) -> Result<Secret> {
        Ok(Zeroizing::new(get_generic_password(SERVICE, account)?))
    }
    pub fn remove(account: &str) -> Result<()> {
        match delete_generic_password(SERVICE, account) {
            Err(e) if e.code() == -25300 => Ok(()), // Already removed in Keychain Access.
            other => Ok(other?),
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) mod store {
    use super::*;
    use std::{
        io::{Read, Write},
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    const STORE_TIMEOUT: Duration = Duration::from_secs(10);
    const MAX_SECRET_OUTPUT: usize = 16_384;

    #[cfg(unix)]
    fn kill_child(pid: u32, child: &mut Child) {
        if let Some(id) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(not(unix))]
    fn kill_child(_pid: u32, child: &mut Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    pub(super) fn run_command(
        mut cmd: Command,
        key: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Secret> {
        for var in [
            "TOTEMCLI_API_KEY",
            "TOTEMCLI_ROUTER_KEY",
            "TOTEMCODE_API_KEY",
            "TOTEMCODE_ROUTER_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "OPENROUTER_API_KEY",
            "GEMINI_API_KEY",
            "AI_GATEWAY_API_KEY",
            "CODEX_API_KEY",
        ] {
            cmd.env_remove(var);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .stdin(if key.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pid = child.id();
        if let Some(bytes) = key
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin.write_all(bytes)?;
        }
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Zeroizing::new(Vec::new());
            let mut limited = stdout.take(MAX_SECRET_OUTPUT as u64 + 1);
            let res = limited.read_to_end(&mut buf);
            let _ = tx.send(res.map(|_| buf));
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    kill_child(pid, &mut child);
                    anyhow::bail!("Timed out waiting for the OS credential store.");
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(err) => {
                    kill_child(pid, &mut child);
                    return Err(err.into());
                }
            }
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        let output = match rx.recv_timeout(remaining.max(Duration::from_millis(100))) {
            Ok(res) => res?,
            Err(_) => anyhow::bail!("Timed out reading from the OS credential store."),
        };
        ensure!(
            output.len() <= MAX_SECRET_OUTPUT,
            "OS credential store returned an oversized value."
        );
        ensure!(
            status.success(),
            "Unlock the OS credential store and try again."
        );
        Ok(output)
    }

    fn run(action: &str, account: &str, key: Option<&[u8]>) -> Result<Secret> {
        ensure!(store_name().is_some(), "No OS credential store available.");
        let mut cmd = Command::new("/usr/bin/secret-tool");
        cmd.arg(action);
        if key.is_some() {
            cmd.arg("--label=TotemCLI API");
        }
        cmd.args(["application", "totemcli", "endpoint", account]);
        run_command(cmd, key, STORE_TIMEOUT)
    }
    pub fn save(account: &str, key: &[u8]) -> Result<()> {
        run("store", account, Some(key)).map(drop)
    }
    pub fn load(account: &str) -> Result<Secret> {
        run("lookup", account, None)
    }
    pub fn remove(account: &str) -> Result<()> {
        run("clear", account, None).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_paths_credentials_and_non_loopback_http() {
        assert_eq!(
            normalize("https://api.openai.com/v1/").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize("http://127.0.0.1:11434/v1").unwrap(),
            "http://127.0.0.1:11434/v1"
        );
        for bad in [
            "http://api.openai.com/v1",
            "https://user:pass@api.openai.com/v1",
            "https://api.openai.com/v1?x=1",
            "https://api.openai.com/v1#frag",
            "https://api.openai.com/v1/chat/completions",
            "https://api.openai.com/v1/responses",
            "https://api.openai.com/v1/messages",
            "https://api.openai.com/v1/models",
            "https://api.openai.com/v1 extra",
        ] {
            assert!(normalize(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn valid_model_and_validate_key_enforce_boundaries() {
        assert!(valid_model("gpt-5"));
        assert!(valid_model("openai/gpt-oss-20b"));
        assert!(!valid_model(""));
        assert!(!valid_model("-bad"));
        assert!(!valid_model("@alias"));
        assert!(!valid_model("codex"));
        assert!(!valid_model("has space"));

        assert_eq!(validate(b"sk-test-123").unwrap(), "sk-test-123");
        assert!(validate(b"").is_err());
        assert!(validate(b"sk test").is_err());
        assert!(validate(&vec![b'a'; 4097]).is_err());
    }

    #[test]
    fn saved_load_from_rejects_symlinks_duplicates_and_excess_servers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
        }
        assert!(Saved::load_from(dir.path())?.servers.is_empty());

        let conn_path = dir.path().join("connections");
        let valid = Saved {
            active: Some("https://api.openai.com/v1".into()),
            servers: vec!["https://api.openai.com/v1".into()],
        };
        journal::write_private(&conn_path, &valid)?;
        assert_eq!(Saved::load_from(dir.path())?.servers.len(), 1);

        // Duplicate entries rejected.
        let dup = Saved {
            active: Some("https://api.openai.com/v1".into()),
            servers: vec![
                "https://api.openai.com/v1".into(),
                "https://api.openai.com/v1".into(),
            ],
        };
        journal::write_private(&conn_path, &dup)?;
        assert!(Saved::load_from(dir.path()).is_err());

        // More than 24 servers rejected.
        let too_many = Saved {
            active: None,
            servers: (0..25)
                .map(|i| format!("https://example{i}.invalid/v1"))
                .collect(),
        };
        journal::write_private(&conn_path, &too_many)?;
        assert!(Saved::load_from(dir.path()).is_err());

        // Unknown active server rejected.
        let bad_active = Saved {
            active: Some("https://other.invalid/v1".into()),
            servers: vec!["https://api.openai.com/v1".into()],
        };
        journal::write_private(&conn_path, &bad_active)?;
        assert!(Saved::load_from(dir.path()).is_err());

        // Dangling symlink rejected before try_exists().
        #[cfg(unix)]
        {
            std::fs::remove_file(&conn_path)?;
            std::os::unix::fs::symlink(dir.path().join("missing-target"), &conn_path)?;
            assert!(Saved::load_from(dir.path()).is_err());
        }
        Ok(())
    }

    #[cfg(all(not(target_os = "macos"), unix))]
    #[test]
    fn store_run_command_enforces_timeout_and_output_cap() -> Result<()> {
        use std::process::Command;
        use std::time::{Duration, Instant};

        let mut ok = Command::new("/bin/sh");
        ok.args(["-c", "printf '%s' sk-secret-value"]);
        let secret = store::run_command(ok, None, Duration::from_secs(5))?;
        assert_eq!(&*secret, b"sk-secret-value");

        let mut hang = Command::new("/bin/sh");
        hang.args(["-c", "sleep 5"]);
        let started = Instant::now();
        let err = store::run_command(hang, None, Duration::from_millis(150)).unwrap_err();
        assert!(err.to_string().contains("Timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut huge = Command::new("/bin/sh");
        huge.args(["-c", "head -c 20000 /dev/zero | tr '\\0' 'x'"]);
        let err = store::run_command(huge, None, Duration::from_secs(5)).unwrap_err();
        assert!(err.to_string().contains("oversized"), "{err}");
        Ok(())
    }
}
