//! Optional Linux-container verifier. The operator pins a local image ID.
//! No image pulls, repository Dockerfiles, shell commands or workspace mounts.
use super::*;

pub(super) fn image() -> Result<Option<String>> {
    let Some(value) = crate::provider::setting("TOTEMCLI_VERIFY_IMAGE") else {
        return Ok(None);
    };
    let value = value.to_str().context("Expected a local Docker image ID")?;
    ensure!(
        value
            .strip_prefix("sha256:")
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())),
        "TOTEMCLI_VERIFY_IMAGE must be the full sha256 ID of a trusted local Docker image"
    );
    Ok(Some(value.to_owned()))
}

#[cfg(unix)]
fn socket() -> Result<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let desktop = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|h| h.join(".docker/run/docker.sock"));
    desktop
        .into_iter()
        .chain([PathBuf::from("/var/run/docker.sock")])
        .find(|p| p.metadata().is_ok_and(|m| m.file_type().is_socket()))
        .context("A local Docker socket is required for TOTEMCLI_VERIFY_IMAGE")
}

#[cfg(not(unix))]
fn socket() -> Result<PathBuf> {
    if cfg!(windows) {
        bail!("not supported on Windows: container verification requires a local Unix socket")
    }
    bail!("Container verification requires a local Unix socket")
}

pub(super) fn command(work: &Path, image: &str, runtime: &str) -> Result<Command> {
    let directory = work.parent().context("Missing private staging folder")?;
    let mount = work
        .to_str()
        .filter(|s| !s.contains([',', '"', '\n', '\r']))
        .context("Unusable temporary directory for container checks")?;
    let mut cmd = Command::new(executable("docker")?);
    // Ignore remote contexts, Docker configuration, cloud credentials and
    // project settings. The container receives only a private staged copy.
    cmd.env_clear()
        .env("HOME", directory)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(directory)
        .kill_on_drop(true)
        .arg("--host")
        .arg(format!("unix://{}", socket()?.display()))
        .args([
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=64",
            "--memory=384m",
            "--cpus=1",
            "--user=65534:65534",
            "--interactive",
            "--workdir=/checks",
            "--mount",
        ])
        .arg(format!("type=bind,src={mount},dst=/checks,readonly"))
        // Bound execution inside the container even if the client is interrupted.
        .args([
            "--entrypoint=/usr/bin/timeout",
            image,
            "-k",
            "1s",
            "22s",
            runtime,
        ]);
    Ok(cmd)
}
