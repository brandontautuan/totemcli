//! Optional Linux-container verifier. The operator pins a local image ID.
//! No image pulls, repository Dockerfiles, shell commands or workspace mounts.
use super::*;
use std::ffi::OsStr;

const MEMORY_LIMIT: &str = "384m";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Runtime {
    Docker,
    Podman,
}

impl Runtime {
    fn binary(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    fn host_flag(self) -> &'static str {
        match self {
            Self::Docker => "--host",
            Self::Podman => "--url",
        }
    }
}

fn parse_image(value: &OsStr) -> Result<String> {
    let value = value
        .to_str()
        .context("Expected a local container image ID")?;
    ensure!(
        value
            .strip_prefix("sha256:")
            .is_some_and(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())),
        "TOTEMCLI_VERIFY_IMAGE must be the full sha256 ID of a trusted local container image"
    );
    Ok(value.to_owned())
}

pub(super) fn image() -> Result<Option<String>> {
    let Some(value) = crate::provider::setting("TOTEMCLI_VERIFY_IMAGE") else {
        return Ok(None);
    };
    parse_image(&value).map(Some)
}

fn abs_dir(value: Option<&OsStr>) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && !p.as_os_str().is_empty())
}

fn docker_sockets(home: Option<&OsStr>, xdg_runtime: Option<&OsStr>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = abs_dir(home) {
        candidates.push(dir.join(".docker/run/docker.sock"));
    }
    if let Some(dir) = abs_dir(xdg_runtime) {
        candidates.push(dir.join("docker.sock"));
    }
    candidates.push(PathBuf::from("/var/run/docker.sock"));
    candidates
}

fn podman_sockets(xdg_runtime: Option<&OsStr>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = abs_dir(xdg_runtime) {
        candidates.push(dir.join("podman/podman.sock"));
    }
    candidates.push(PathBuf::from("/run/podman/podman.sock"));
    candidates
}

#[cfg(unix)]
fn is_unix_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    path.metadata().is_ok_and(|m| m.file_type().is_socket())
}

#[cfg(not(unix))]
fn is_unix_socket(_path: &Path) -> bool {
    false
}

fn select_endpoint<F, S>(
    home: Option<&OsStr>,
    xdg_runtime: Option<&OsStr>,
    find_bin: F,
    is_socket: S,
    system_sockets: bool,
) -> Result<(Runtime, PathBuf, PathBuf)>
where
    F: Fn(&str) -> Result<PathBuf>,
    S: Fn(&Path) -> bool,
{
    let try_runtime =
        |rt: Runtime, mut sockets: Vec<PathBuf>| -> Option<(Runtime, PathBuf, PathBuf)> {
            if !system_sockets {
                sockets.pop();
            }
            let bin = find_bin(rt.binary()).ok()?;
            let sock = sockets.into_iter().find(|p| is_socket(p))?;
            Some((rt, bin, sock))
        };
    try_runtime(Runtime::Docker, docker_sockets(home, xdg_runtime))
        .or_else(|| try_runtime(Runtime::Podman, podman_sockets(xdg_runtime)))
        .context("A local Docker or Podman socket is required for TOTEMCLI_VERIFY_IMAGE")
}

#[cfg(unix)]
fn endpoint() -> Result<(Runtime, PathBuf, PathBuf)> {
    select_endpoint(
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
        executable,
        is_unix_socket,
        true,
    )
}

#[cfg(not(unix))]
fn endpoint() -> Result<(Runtime, PathBuf, PathBuf)> {
    bail!("Container verification requires a local Unix socket")
}

fn build_command(
    work: &Path,
    image: &str,
    runtime_cmd: &str,
    container_rt: Runtime,
    program: &Path,
    socket: &Path,
) -> Result<Command> {
    let directory = work.parent().context("Missing private staging folder")?;
    let mount = work
        .to_str()
        .filter(|s| !s.is_empty() && !s.contains([',', '"']) && !s.chars().any(char::is_control))
        .context("Unusable temporary directory for container checks")?;
    let sock_str = socket
        .to_str()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .context("Unusable container socket path")?;
    let mut cmd = Command::new(program);
    // Ignore remote contexts, runtime configuration, cloud credentials and
    // project settings. The container receives only a private staged copy.
    cmd.env_clear()
        .env("HOME", directory)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(directory)
        .kill_on_drop(true)
        .arg(container_rt.host_flag())
        .arg(format!("unix://{sock_str}"))
        .args([
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--ipc=none",
            "--pids-limit=64",
            "--memory",
            MEMORY_LIMIT,
            // Match memory-swap to memory so the runtime does not grant 2x RAM via swap.
            "--memory-swap",
            MEMORY_LIMIT,
            "--cpus=1",
            "--ulimit=core=0",
            "--ulimit=nofile=256:256",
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
            runtime_cmd,
        ]);
    Ok(cmd)
}

pub(super) fn command(work: &Path, image: &str, runtime: &str) -> Result<Command> {
    let (container_rt, program, socket) = endpoint()?;
    build_command(work, image, runtime, container_rt, &program, &socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn parse_image_requires_full_sha256_digest() {
        let valid = format!("sha256:{}", "a".repeat(64));
        assert_eq!(parse_image(OsStr::new(&valid)).unwrap(), valid);
        for bad in [
            "node:latest",
            "node:24-bookworm",
            "sha256:deadbeef",
            &format!("sha256:{}", "a".repeat(63)),
            &format!("sha256:{}", "a".repeat(65)),
            &format!("sha256:{}g", "a".repeat(63)),
        ] {
            assert!(parse_image(OsStr::new(bad)).is_err(), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_prefers_private_and_rootless_docker_sockets() -> Result<()> {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir()?;
        let home = dir.path().join("home");
        let xdg = dir.path().join("xdg");
        let desktop_sock = home.join(".docker/run/docker.sock");
        let rootless_sock = xdg.join("docker.sock");
        fs::create_dir_all(desktop_sock.parent().unwrap())?;
        fs::create_dir_all(&xdg)?;
        let _rootless_guard = UnixListener::bind(&rootless_sock)?;

        // Relative HOME/XDG_RUNTIME_DIR must never resolve to a local socket.
        assert!(
            select_endpoint(
                Some(OsStr::new("relative-home")),
                Some(OsStr::new("relative-xdg")),
                |b| Ok(PathBuf::from(format!("/usr/bin/{b}"))),
                is_unix_socket,
                false,
            )
            .is_err()
        );

        // Rootless Docker socket is picked when Docker Desktop socket is absent.
        let (rt, _, sock) = select_endpoint(
            Some(home.as_os_str()),
            Some(xdg.as_os_str()),
            |b| Ok(PathBuf::from(format!("/usr/bin/{b}"))),
            is_unix_socket,
            false,
        )?;
        assert_eq!(rt, Runtime::Docker);
        assert_eq!(sock, rootless_sock);

        // Non-socket regular file in Docker Desktop path must be ignored.
        fs::write(&desktop_sock, b"not a socket")?;
        let (_, _, sock) = select_endpoint(
            Some(home.as_os_str()),
            Some(xdg.as_os_str()),
            |b| Ok(PathBuf::from(format!("/usr/bin/{b}"))),
            is_unix_socket,
            false,
        )?;
        assert_eq!(sock, rootless_sock);

        // Actual Docker Desktop socket takes precedence once bound.
        fs::remove_file(&desktop_sock)?;
        let _desktop_guard = UnixListener::bind(&desktop_sock)?;
        let (_, _, sock) = select_endpoint(
            Some(home.as_os_str()),
            Some(xdg.as_os_str()),
            |b| Ok(PathBuf::from(format!("/usr/bin/{b}"))),
            is_unix_socket,
            false,
        )?;
        assert_eq!(sock, desktop_sock);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_falls_back_to_rootless_podman_with_url_flag() -> Result<()> {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir()?;
        let xdg = dir.path().join("xdg");
        let podman_sock = xdg.join("podman/podman.sock");
        fs::create_dir_all(podman_sock.parent().unwrap())?;
        let _guard = UnixListener::bind(&podman_sock)?;

        let (rt, bin, sock) = select_endpoint(
            None,
            Some(xdg.as_os_str()),
            |b| {
                if b == "podman" {
                    Ok(PathBuf::from("/usr/bin/podman"))
                } else {
                    bail!("missing {b}")
                }
            },
            is_unix_socket,
            false,
        )?;
        assert_eq!(rt, Runtime::Podman);
        assert_eq!(rt.host_flag(), "--url");
        assert_eq!(bin, PathBuf::from("/usr/bin/podman"));
        assert_eq!(sock, podman_sock);
        Ok(())
    }

    #[test]
    fn build_command_enforces_isolation_and_clean_env() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let work = dir.path().join("checks");
        fs::create_dir(&work)?;
        let image = format!("sha256:{}", "b".repeat(64));
        let sock = dir.path().join("docker.sock");
        let cmd = build_command(
            &work,
            &image,
            "python3",
            Runtime::Docker,
            Path::new("/usr/bin/docker"),
            &sock,
        )?;
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), OsStr::new("/usr/bin/docker"));
        assert_eq!(std_cmd.get_current_dir(), Some(dir.path()));

        let envs: Vec<(OsString, Option<OsString>)> = std_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            envs,
            vec![
                (
                    OsString::from("HOME"),
                    Some(dir.path().as_os_str().to_owned())
                ),
                (
                    OsString::from("PATH"),
                    Some(OsString::from("/usr/bin:/bin"))
                ),
            ]
        );

        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for required in [
            "--host",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--ipc=none",
            "--pids-limit=64",
            "--memory",
            "--memory-swap",
            "--cpus=1",
            "--ulimit=core=0",
            "--ulimit=nofile=256:256",
            "--user=65534:65534",
            "--workdir=/checks",
            "--entrypoint=/usr/bin/timeout",
        ] {
            assert!(args.iter().any(|a| a == required), "missing {required}");
        }
        assert!(
            args.iter()
                .any(|a| a == &format!("type=bind,src={},dst=/checks,readonly", work.display()))
        );
        Ok(())
    }

    #[test]
    fn build_command_rejects_mount_metacharacters() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let image = format!("sha256:{}", "c".repeat(64));
        let sock = dir.path().join("docker.sock");
        for bad in ["a,b", "a\"b", "a\nb", "a\rb"] {
            let work = dir.path().join(bad);
            assert!(
                build_command(
                    &work,
                    &image,
                    "node",
                    Runtime::Docker,
                    Path::new("/usr/bin/docker"),
                    &sock,
                )
                .is_err(),
                "{bad}"
            );
        }
        Ok(())
    }
}
