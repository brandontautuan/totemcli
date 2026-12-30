//! Use an operator-owned connector only for explicit routing. Its credential
//! stays in the connector's child. The main process sees only the decision.
use super::{Provider, read_json};
use crate::native::Worker;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

#[derive(Default)]
pub struct Tunnel(Mutex<Option<Link>>);

struct Link {
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    worker: Worker,
    _dir: tempfile::TempDir,
}

impl Tunnel {
    pub async fn route(&self, payload: &Value) -> Result<Value> {
        let mut data = serde_json::to_vec(payload)?;
        ensure!(data.len() <= 200_000, "Router request too large");
        data.push(b'\n');
        let mut cache = self.0.lock().await;
        // A timeout or Ctrl+C drops the connection. Never let a late reply
        // answer the next request, and never implicitly repeat a route.
        if let Some(active) = cache.as_mut()
            && active.worker.0.try_wait()?.is_some()
        {
            *cache = None;
        }
        let mut link = match cache.take() {
            Some(link) => link,
            _ => Link::start().await.context("AWS router unavailable. Check the connector, AWS sign-in and tunnel port. Solo work is still available.")?,
        };
        link.input
            .as_mut()
            .unwrap()
            .write_all(&data)
            .await
            .context("AWS connector closed. Retry /route to reconnect.")?;
        let reply: Value = serde_json::from_str(&link.line().await?)?;
        ensure!(
            reply.get("agentId").is_some(),
            "AWS router rejected the request. Check the connection and router credentials."
        );
        *cache = Some(link);
        Ok(reply)
    }
}

const SCRUBBED_ENV: &[&str] = &[
    "TOTEMCLI_API_KEY",
    "TOTEMCLI_BASE_URL",
    "TOTEMCLI_ROUTER_KEY",
    "TOTEMCLI_ROUTER_URL",
    "TOTEMCODE_API_KEY",
    "TOTEMCODE_BASE_URL",
    "TOTEMCODE_ROUTER_KEY",
    "TOTEMCODE_ROUTER_URL",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "OPENROUTER_API_KEY",
    "AI_GATEWAY_API_KEY",
    "DATABASE_URL",
    "NODE_AUTH_TOKEN",
    "GIT_ASKPASS",
];

fn validate_owner_only(path: &Path, expect_dir: bool, message: &str) -> Result<()> {
    let meta = path
        .symlink_metadata()
        .context("Install ~/.local/share/totemcode/connect.sh")?;
    if expect_dir {
        ensure!(meta.is_dir(), "Expected a regular connector directory");
    } else {
        ensure!(meta.is_file(), "Expected a regular connection script");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0,
            "{message}"
        );
    }
    #[cfg(not(unix))]
    let _ = message;
    Ok(())
}

fn validate_connector(home: &Path) -> Result<PathBuf> {
    ensure!(home.is_absolute(), "Expected an absolute home directory");
    for rel in [".local", ".local/share", ".local/share/totemcode"] {
        validate_owner_only(
            &home.join(rel),
            true,
            "Restrict write access to the connector directory",
        )?;
    }
    let connector = home.join(".local/share/totemcode/connect.sh");
    validate_owner_only(&connector, false, "Restrict write access to the connector")?;
    Ok(connector)
}

fn connector_command(connector: &Path, exe: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(connector);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.arg(exe)
        .arg("--internal-router")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in SCRUBBED_ENV {
        cmd.env_remove(key);
    }
    cmd
}

impl Link {
    async fn start() -> Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?);
        let connector = validate_connector(&home)?;
        eprintln!("  Opening private AWS router connection · Ctrl+C to cancel");
        let dir = tempfile::tempdir()?;
        let exe = env::current_exe()?;
        let mut child = connector_command(&connector, &exe, dir.path()).spawn()?;
        let mut link = Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            worker: Worker(child),
            _dir: dir,
        };
        ensure!(
            link.line().await?.trim() == "ready",
            "Invalid connector handshake"
        );
        Ok(link)
    }

    async fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        (&mut self.output).take(8192).read_line(&mut line).await?;
        ensure!(
            line.ends_with('\n'),
            "AWS connector disconnected. Check /route before retrying."
        );
        Ok(line)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // EOF lets the connector run its EXIT trap. Worker handles a stalled
        // connector or an interruption during setup.
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_millis(150);
        while matches!(self.worker.0.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

pub async fn serve() -> Result<()> {
    let provider = Provider::new()?;
    let url = provider
        .router
        .as_deref()
        .context("Connector supplied no router")?;
    ensure!(
        url.starts_with("http://127.0.0.1:") && url.ends_with("/v1/route"),
        "Expected a local forwarded router"
    );
    println!("ready");
    std::io::stdout().flush()?;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        ensure!(line.len() <= 200_000, "Router request too large");
        serde_json::from_str::<Value>(&line)?;
        let response = provider
            .request(url, "TOTEMCLI_ROUTER_KEY", Some(line.into_bytes()))
            .await?;
        let decision = read_json(response).await?;
        ensure!(decision.get("agentId").is_some(), "Invalid router decision");
        println!(
            "{}",
            json!({"agentId": decision["agentId"], "abstained": decision["abstained"]})
        );
        std::io::stdout().flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[cfg(unix)]
    fn create_connector_tree(home: &Path, dir_mode: u32, file_mode: u32) -> Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let dir = home.join(".local/share/totemcode");
        std::fs::create_dir_all(&dir)?;
        for rel in [".local", ".local/share", ".local/share/totemcode"] {
            std::fs::set_permissions(home.join(rel), std::fs::Permissions::from_mode(dir_mode))?;
        }
        let script = dir.join("connect.sh");
        std::fs::write(&script, "#!/bin/sh\necho ready\n")?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(file_mode))?;
        Ok(script)
    }

    #[test]
    fn validate_connector_rejects_relative_home() {
        assert!(validate_connector(Path::new("relative-home")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_connector_accepts_owner_controlled_tree() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let expected = create_connector_tree(dir.path(), 0o700, 0o700)?;
        assert_eq!(validate_connector(dir.path())?, expected);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn validate_connector_rejects_symlinks_in_script_or_parent_dirs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("real.sh");
        std::fs::write(&target, "#!/bin/sh\n")?;

        // Symlinked connect.sh
        let home_a = dir.path().join("home-a");
        std::fs::create_dir_all(home_a.join(".local/share/totemcode"))?;
        std::os::unix::fs::symlink(&target, home_a.join(".local/share/totemcode/connect.sh"))?;
        assert!(validate_connector(&home_a).is_err());

        // Symlinked parent directory (.local/share/totemcode)
        let home_b = dir.path().join("home-b");
        let real_dir = dir.path().join("real-dir");
        std::fs::create_dir_all(&real_dir)?;
        std::fs::write(real_dir.join("connect.sh"), "#!/bin/sh\n")?;
        std::fs::create_dir_all(home_b.join(".local/share"))?;
        std::os::unix::fs::symlink(&real_dir, home_b.join(".local/share/totemcode"))?;
        assert!(validate_connector(&home_b).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn validate_connector_rejects_group_or_world_writable_paths() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir_a = tempfile::tempdir()?;
        create_connector_tree(dir_a.path(), 0o755, 0o775)?;
        assert!(validate_connector(dir_a.path()).is_err());

        let dir_b = tempfile::tempdir()?;
        create_connector_tree(dir_b.path(), 0o755, 0o700)?;
        std::fs::set_permissions(
            dir_b.path().join(".local/share/totemcode"),
            std::fs::Permissions::from_mode(0o775),
        )?;
        assert!(validate_connector(dir_b.path()).is_err());

        let dir_c = tempfile::tempdir()?;
        create_connector_tree(dir_c.path(), 0o755, 0o700)?;
        std::fs::set_permissions(
            dir_c.path().join(".local/share"),
            std::fs::Permissions::from_mode(0o777),
        )?;
        assert!(validate_connector(dir_c.path()).is_err());
        Ok(())
    }

    #[test]
    fn connector_command_scrubs_unrelated_secrets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let connector = dir.path().join("connect.sh");
        let exe = dir.path().join("totemcli");
        let cmd = connector_command(&connector, &exe, dir.path());
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), connector.as_os_str());
        assert_eq!(std_cmd.get_current_dir(), Some(dir.path()));
        assert_eq!(
            std_cmd.get_args().collect::<Vec<_>>(),
            vec![exe.as_os_str(), OsStr::new("--internal-router")]
        );
        let removed: Vec<&OsStr> = std_cmd
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then_some(k))
            .collect();
        for key in SCRUBBED_ENV {
            assert!(
                removed.contains(&OsStr::new(key)),
                "missing env_remove({key})"
            );
        }
        assert!(!removed.contains(&OsStr::new("SSH_AUTH_SOCK")));
        Ok(())
    }
}
