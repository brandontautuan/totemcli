//! Native Linux verifier. bubblewrap gives checked code the limits that the
//! `sandbox-exec` profile gives it on macOS. There is no unsandboxed fallback.
//!
//! Checked code gets no /proc. Python could otherwise read the runner's
//! completion marker from /proc/self/mem and print a pass for broken code.
use super::*;
use nix::libc;
use std::{io::Seek, os::fd::AsFd};

// The distribution path only. Ubuntu's AppArmor profile is tied to it, and a
// `bwrap` earlier on PATH must not decide how checks are isolated.
const BWRAP: &str = "/usr/bin/bwrap";

/// Shared by every check and by `totemcli doctor`, so the report tests the
/// namespaces and mounts that every check needs. Compilers also get /proc.
const BASE: &[&str] = &[
    "--unshare-all",
    "--die-with-parent",
    "--new-session",
    "--ro-bind",
    "/usr",
    "/usr",
    // The library search cache has no private data. Without it, runtimes in
    // /usr/local cannot find their shared libraries.
    "--ro-bind-try",
    "/etc/ld.so.cache",
    "/etc/ld.so.cache",
    "--dev-bind",
    "/dev/null",
    "/dev/null",
    "--dev-bind",
    "/dev/urandom",
    "/dev/urandom",
];

/// Arguments for a harmless command in the same kind of sandbox.
pub(crate) fn probe() -> (&'static Path, Vec<String>) {
    let mut args: Vec<String> = BASE.iter().map(|&arg| arg.to_owned()).collect();
    args.extend(system_links());
    args.extend(["/usr/bin/env", "echo", "ready"].map(str::to_owned));
    (Path::new(BWRAP), args)
}

/// Most distributions link /bin and /lib into /usr. Others keep directories.
fn system_links() -> Vec<String> {
    ["/bin", "/lib", "/lib32", "/lib64"]
        .into_iter()
        .filter_map(|path| {
            if let Ok(target) = fs::read_link(path) {
                let target = target.to_str()?.to_owned();
                return Some(["--symlink".to_owned(), target, path.to_owned()]);
            }
            Path::new(path)
                .is_dir()
                .then(|| ["--ro-bind".to_owned(), path.to_owned(), path.to_owned()])
        })
        .flatten()
        .collect()
}

/// Let checked code start threads but no processes. A helper process could
/// inspect the runner's memory with native calls that the runner refuses.
fn no_new_processes() -> Vec<libc::sock_filter> {
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;
    // No architecture has this value, so checks stop instead of running
    // without a filter that was written for them.
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    const ARCH: u32 = 0;
    // The 32-bit x32 calls share the x86_64 architecture value.
    const X32: u32 = 0x4000_0000;
    // Offsets in the kernel's `struct seccomp_data`. Both targets are little
    // endian, so the low half of the first argument comes first.
    const NUMBER: u32 = 0;
    const ARCHITECTURE: u32 = 4;
    const FLAGS: u32 = 16;

    let load = |offset| (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, offset);
    let equal = |value, yes, no| (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K, yes, no, value);
    let answer = |value| (libc::BPF_RET | libc::BPF_K, 0, 0, value);
    let errno = |code: i32| answer(libc::SECCOMP_RET_ERRNO | code as u32);

    let mut rules = vec![
        load(ARCHITECTURE),
        equal(ARCH, 1, 0),
        answer(libc::SECCOMP_RET_KILL_PROCESS),
        load(NUMBER),
        (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K, 0, 1, X32),
        errno(libc::EPERM),
        // A filter cannot follow clone3's pointer to its flags. libc retries
        // with clone when the kernel reports that clone3 does not exist.
        equal(libc::SYS_clone3 as u32, 0, 1),
        errno(libc::ENOSYS),
    ];
    #[cfg(target_arch = "x86_64")]
    for call in [libc::SYS_fork, libc::SYS_vfork] {
        rules.extend([equal(call as u32, 0, 1), errno(libc::EPERM)]);
    }
    rules.extend([
        equal(libc::SYS_clone as u32, 0, 3),
        load(FLAGS),
        (
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K,
            1,
            0,
            libc::CLONE_THREAD as u32,
        ),
        errno(libc::EPERM),
        answer(libc::SECCOMP_RET_ALLOW),
    ]);
    rules
        .into_iter()
        .map(|(code, jt, jf, k)| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        })
        .collect()
}

/// Pass the filter to bubblewrap on an inherited descriptor.
fn forbid_processes(cmd: &mut Command) -> Result<()> {
    let mut file = tempfile::tempfile()?;
    for rule in no_new_processes() {
        file.write_all(&rule.code.to_ne_bytes())?;
        file.write_all(&[rule.jt, rule.jf])?;
        file.write_all(&rule.k.to_ne_bytes())?;
    }
    file.rewind()?;
    cmd.arg("--seccomp")
        .arg(std::os::fd::AsRawFd::as_raw_fd(&file).to_string());
    // SAFETY: the closure makes one async-signal-safe call and allocates
    // nothing. It owns the file, so the descriptor stays open until the
    // command is dropped. Only this child inherits it.
    unsafe {
        cmd.pre_exec(move || {
            rustix::io::fcntl_setfd(file.as_fd(), rustix::io::FdFlags::empty())?;
            Ok(())
        });
    }
    Ok(())
}

pub(super) fn isolated(
    work: &Path,
    program: &Path,
    runtime: &Path,
    compiler: Option<&Path>,
) -> Result<Command> {
    ensure!(
        Path::new(BWRAP).is_file(),
        "Isolated checks on Linux require bubblewrap at {BWRAP}. Install the bubblewrap package, then run totemcli doctor."
    );
    // ~/bin/python3 would otherwise expose the whole home directory.
    ensure!(
        !std::env::var_os("HOME").is_some_and(|home| Path::new(&home).starts_with(runtime)),
        "Check setup failed. The selected runtime needs its own install folder, not one that contains your home directory."
    );
    let build = work.join(".build");
    let mut cmd = Command::new(BWRAP);
    cmd.current_dir("/")
        .env_clear()
        .env("HOME", work)
        .env("TMPDIR", &build)
        .env("PATH", "/usr/bin:/bin")
        // The loader normally reads /proc to find libraries stored beside a
        // relocatable Python or Rust toolchain. See LD_ORIGIN_PATH in ld.so(8).
        .env("LD_ORIGIN_PATH", program.parent().unwrap_or(work))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .args(BASE)
        .args(system_links());
    let mut bind = |mode: &str, path: &Path| {
        cmd.arg(mode).arg(path).arg(path);
    };
    if !runtime.starts_with("/usr") && runtime != work {
        bind("--ro-bind", runtime);
    }
    bind("--ro-bind", work);
    if compiler.is_some() {
        // Compilers start linkers and write output. The checked program runs
        // later in a new sandbox without either permission.
        bind("--bind", &build);
        bind("--bind-try", &work.join("Cargo.lock"));
        bind("--ro-bind-try", Path::new("/etc/alternatives"));
        // Rust's bundled linker finds itself through /proc/self/exe. This
        // sandbox holds no completion marker, its /proc shows no host process,
        // and build scripts are refused before Cargo compiles anything.
        cmd.args(["--proc", "/proc"]);
    } else {
        forbid_processes(&mut cmd)?;
    }
    cmd.args(["--remount-ro", "/", "--chdir"])
        .arg(work)
        .arg("--")
        .arg(program);
    Ok(cmd)
}

pub(super) fn isolated_node(work: &Path) -> Result<Command> {
    let program = executable("node")?.canonicalize()?;
    let mut cmd = isolated(work, &program, &program, None)?;
    cmd.env("OPENSSL_CONF", "/dev/null");
    Ok(cmd)
}
