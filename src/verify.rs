//! Run only the operator's test entry point. No command strings from a model.
use crate::{provider::clean, workspace::Source};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[path = "cargo_check.rs"]
mod cargo_check;
#[path = "verify_container.rs"]
mod container;
#[cfg(target_os = "linux")]
#[path = "verify_linux.rs"]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
use linux::{isolated, isolated_node};

pub struct Check {
    pub passed: bool,
    pub output: String,
    pub evidence: String,
    pub guard_failed: bool,
}

impl Check {
    // A traceback can identify a line in an already selected *visible* check.
    // Never forward traceback text, runtime values, or a lookup outside that
    // exact file. This is a hint only, never part of the acceptance decision.
    pub fn visible_assertion<'a>(&self, entry: &'a Source) -> Option<&'a str> {
        if self.passed || self.guard_failed || !entry.path.ends_with(".py") {
            return None;
        }
        let prefix = format!("File \"{}\", line ", entry.path);
        let line = self.output.lines().rev().find_map(|row| {
            row.trim_start()
                .strip_prefix(&prefix)?
                .split_once(", in ")?
                .0
                .parse::<usize>()
                .ok()
        })?;
        let text = entry.text.lines().nth(line.checked_sub(1)?)?.trim();
        (text.starts_with("assert ") && text.len() <= 512 && !text.ends_with('\\')).then_some(text)
    }

    // Runner output is untrusted local data, even when the test is public.
    // Send only fixed categories to a repair worker, never stdout or stderr.
    pub fn feedback(&self) -> &'static str {
        for kind in [
            "AssertionError",
            "TypeError",
            "IndexError",
            "KeyError",
            "ValueError",
            "NameError",
            "AttributeError",
            "SyntaxError",
            "ZeroDivisionError",
            "OverflowError",
        ] {
            if let Some(line) = self.output.lines().rev().find(|&line| {
                line == kind || line.strip_prefix(kind).is_some_and(|s| s.starts_with(':'))
            }) {
                // Keep the failed operation without exposing type names,
                // values or exception text from the project.
                if let Some(detail) = line.strip_prefix("TypeError: ") {
                    if detail.contains("unhashable type:") {
                        return "TypeError: unhashable value. Do not use it in a set or as a dictionary key. Consider equality comparisons.";
                    }
                    if detail.starts_with("unsupported operand type") {
                        return "TypeError: unsupported operand types. Check the types on both sides of the operator.";
                    }
                    if detail.ends_with("object is not iterable") {
                        return "TypeError: the code tried to iterate over a non-iterable value.";
                    }
                }
                return kind;
            }
        }
        if self.output.contains("error[E") {
            "Compilation failed. Check the types and signatures against the selected tests."
        } else {
            "Check failed. Compare the implementation with the selected tests."
        }
    }

    pub fn summary(&self) -> String {
        let (primary, guards) = self
            .evidence
            .split_once(" · guard ")
            .unwrap_or((&self.evidence, ""));
        let mut summary = primary
            .split(" · ")
            .filter_map(|part| {
                let Some((label, count)) = part.rsplit_once(' ') else {
                    return Some(part.to_owned());
                };
                if count.parse::<usize>().is_err() {
                    return Some(part.to_owned());
                }
                (count != "0").then(|| {
                    format!(
                        "{count} {}",
                        if count == "1" {
                            label.trim_end_matches('s')
                        } else {
                            label
                        }
                    )
                })
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if !guards.is_empty() {
            let n = 1 + guards.matches(" · guard ").count();
            summary.push_str(&format!(" · {n} guard{}", if n == 1 { "" } else { "s" }));
        }
        summary
    }
}

/// Identifiers outside comments and literals. Raw identifiers lose their `r#`.
fn rust_idents(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let (mut i, mut out) = (0, Vec::new());
    let ident = |c: u8| c == b'_' || c.is_ascii_alphanumeric();
    // Skip a string body starting after the opening quote; `hashes` for raw strings.
    let skip_str = |mut i: usize, raw: bool, hashes: usize| -> usize {
        while i < b.len() {
            if !raw && b[i] == b'\\' {
                i += 2;
                continue;
            }
            if b[i] == b'"'
                && b[i + 1..]
                    .iter()
                    .take(hashes)
                    .filter(|&&c| c == b'#')
                    .count()
                    == hashes
            {
                return i + 1 + hashes;
            }
            i += 1;
        }
        i
    };
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let (mut depth, mut j) = (1, i + 2);
            while j < b.len() && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            i = j;
        } else if c == b'"' {
            i = skip_str(i + 1, false, 0);
        } else if c == b'\'' {
            // A char literal closes within a few bytes; a lifetime does not.
            let end = if b.get(i + 1) == Some(&b'\\') {
                b[i + 2..]
                    .iter()
                    .position(|&c| c == b'\'')
                    .map(|p| i + 3 + p)
            } else {
                let width = text[i + 1..].chars().next().map_or(1, char::len_utf8);
                (b.get(i + 1 + width) == Some(&b'\'')).then_some(i + 2 + width)
            };
            i = end.unwrap_or(i + 1);
        } else if ident(c) && !c.is_ascii_digit() {
            let start = i;
            while i < b.len() && ident(b[i]) {
                i += 1;
            }
            let word = &text[start..i];
            let raw_prefix = matches!(word, "r" | "br" | "cr");
            if raw_prefix && b.get(i) == Some(&b'#') && b.get(i + 1).is_some_and(|&c| ident(c)) {
                // Raw identifier r#name.
                let s = i + 1;
                i = s;
                while i < b.len() && ident(b[i]) {
                    i += 1;
                }
                out.push(&text[s..i]);
            } else if raw_prefix && matches!(b.get(i), Some(b'"' | b'#')) {
                let hashes = b[i..].iter().take_while(|&&c| c == b'#').count();
                i = if b.get(i + hashes) == Some(&b'"') {
                    skip_str(i + hashes + 1, true, hashes)
                } else {
                    i + hashes
                };
            } else if matches!(word, "b" | "c") && b.get(i) == Some(&b'"') {
                i = skip_str(i + 1, false, 0);
            } else if word == "b" && b.get(i) == Some(&b'\'') {
                // Byte literal: the quote branch skips its body next.
            } else {
                out.push(word);
            }
        } else if c.is_ascii_digit() {
            while i < b.len() && ident(b[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Checked Rust code runs inside the test binary, so it could print a libtest
/// summary and exit, or read other processes through native calls. Refuse
/// selected sources that can reach those operations instead of trusting a
/// result they could have written.
fn refuse_unverifiable_rust(sources: &[Source]) -> Result<()> {
    const REFUSED: &[&str] = &[
        "exit",
        "stdout",
        "stderr",
        "unsafe",
        "extern",
        "asm",
        "global_asm",
        "naked_asm",
        "no_mangle",
        "export_name",
        "link_section",
        "link_name",
        "include",
        "include_str",
        "include_bytes",
        "libc",
        "nix",
        "rustix",
        "paste",
    ];
    for source in sources.iter().filter(|s| s.path.ends_with(".rs")) {
        let words = rust_idents(&source.text);
        let build_script = Path::new(&source.path).file_name() == Some("build.rs".as_ref());
        if let Some(word) = words.iter().find(|w| {
            REFUSED.contains(w)
                    || (build_script && **w == "Command")
                    // The macOS profile refuses every other program. On Linux
                    // new processes are refused, but a test could still be
                    // replaced by a program that prints a passing summary.
                    || (cfg!(target_os = "linux") && **w == "exec")
        }) {
            bail!(
                "Verification refused. {} uses `{word}`, which checked Rust code could use to fake a passing result or read other processes. Run its tests outside TotemCLI.",
                source.path
            );
        }
    }
    Ok(())
}

fn executable(name: &str) -> Result<PathBuf> {
    if Path::new(name).is_absolute() {
        return Ok(PathBuf::from(name));
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .with_context(|| format!("Cannot find {name} on PATH"))
}

async fn tool_path(tool: &str, args: &[&str], cwd: &Path) -> Result<PathBuf> {
    let result = Command::new(executable(tool)?)
        .args(args)
        .current_dir(cwd)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .output()
        .await?;
    ensure!(result.status.success(), "Cannot resolve {tool} toolchain");
    let path = PathBuf::from(String::from_utf8(result.stdout)?.trim());
    ensure!(path.is_absolute(), "Expected an absolute toolchain path");
    Ok(path)
}

#[cfg(not(target_os = "linux"))]
const RULES: &str = r#"
(version 1)
(deny default)
(import "system.sb")
(deny network*)
(deny process-info*)
(allow process-info* (target self))
(deny sysctl-read (sysctl-name-prefix "kern.proc."))
(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name "kern.osrelease"))
(allow process-exec (literal (param "PROGRAM")))
(allow file-read* file-map-executable
    (subpath (param "WORK")) (subpath (param "RUNTIME"))
    (subpath "/System") (subpath "/usr/lib") (subpath "/usr/share")
    (literal "/dev/null") (literal "/dev/urandom"))
(allow file-write* (literal "/dev/null"))
"#;
#[cfg(not(target_os = "linux"))]
const COMPILER: &str = r#"
(allow process-fork process-exec file-read-metadata sysctl-read)
(deny sysctl-read (sysctl-name-prefix "kern.proc."))
(allow file-read* file-map-executable (subpath (param "DEVELOPER"))
    (literal "/private/etc/ssl/openssl.cnf") (subpath "/Library/Developer") (subpath "/usr/bin") (subpath "/bin"))
(allow file-write* (subpath (param "BUILD")) (literal (param "LOCKFILE")))
(deny process-exec (subpath (param "WORK")))
"#;

#[cfg(not(target_os = "linux"))]
fn sandbox(work: &Path, program: &Path, runtime: &Path) -> Command {
    let build = work.join(".build");
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.current_dir(work)
        .env_clear()
        .env("HOME", work)
        .env("TMPDIR", &build)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, value) in [
        ("PROGRAM", program),
        ("WORK", work),
        ("RUNTIME", runtime),
        ("BUILD", &build),
        ("LOCKFILE", &work.join("Cargo.lock")),
    ] {
        cmd.arg("-D").arg(format!("{key}={}", value.display()));
    }
    cmd
}

#[cfg(not(target_os = "linux"))]
fn isolated(
    work: &Path,
    program: &Path,
    runtime: &Path,
    compiler: Option<&Path>,
) -> Result<Command> {
    let mut cmd = sandbox(work, program, runtime);
    let rules = if let Some(clang) = compiler {
        // Hosted macOS runners use versioned Xcode bundles. Scope compiler
        // reads to the active developer directory, never all of Applications.
        let developer = clang
            .ancestors()
            .find(|p| p.ends_with("Contents/Developer"))
            .unwrap_or_else(|| Path::new("/Library/Developer/CommandLineTools"));
        cmd.arg("-D")
            .arg(format!("DEVELOPER={}", developer.display()))
            .env("DEVELOPER_DIR", developer);
        format!("{RULES}{COMPILER}")
    } else {
        RULES.to_string()
    };
    cmd.arg("-p").arg(rules).arg(program);
    Ok(cmd)
}

#[cfg(not(target_os = "linux"))]
fn isolated_node(work: &Path) -> Result<Command> {
    let program = executable("node")?.canonicalize()?;
    let mut cmd = sandbox(work, &program, &program);
    // Homebrew links the Node executable to versioned shared libraries.
    // Permit dylibs, not a read of the entire package manager prefix.
    let mut rules = format!(
        r##"{RULES}
(allow file-read* file-map-executable
    (regex #"^/(opt/homebrew|usr/local)/(opt|Cellar)/[^/]+/([^/]+/)?lib/[^/]+[.]dylib$"))
(allow file-read-metadata (subpath "/opt/homebrew/opt") (subpath "/opt/homebrew/Cellar")
    (subpath "/usr/local/opt") (subpath "/usr/local/Cellar"))
"##
    );
    // Node realpaths each ancestor during module resolution. Keep the
    // directory names out of the sandbox program itself.
    for (i, ancestor) in work.ancestors().skip(1).enumerate() {
        cmd.arg("-D").arg(format!("P{i}={}", ancestor.display()));
        rules.push_str(&format!(
            "(allow file-read-metadata (literal (param \"P{i}\")))\n"
        ));
    }
    cmd.env("OPENSSL_CONF", "/dev/null")
        .arg("-p")
        .arg(rules)
        .arg(program);
    Ok(cmd)
}

fn challenge() -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("Cannot initialize check channel"))?;
    Ok(format!("{:032x}", u128::from_ne_bytes(nonce)))
}

enum Proof<'a> {
    Python(&'a str, bool),
    Node(&'a str),
    Rust,
    Compiler,
    Cargo,
    CargoTest,
}

fn rust_count(output: &str) -> Option<usize> {
    // libtest prints one line per case and a final summary. Require both
    // and reconcile them with the announced inventory. Ignore no extra reports.
    let mut lines = output.trim().lines();
    let mut header = lines.next()?.split_whitespace();
    if header.next()? != "running" {
        return None;
    }
    let total: usize = header.next()?.parse().ok()?;
    let mut passed = 0;
    let mut ignored = 0;
    for line in lines.filter(|l| !l.is_empty()) {
        if line.starts_with("test result:") {
            let prefix = format!(
                "test result: ok. {passed} passed; 0 failed; {ignored} ignored; 0 measured; 0 filtered out;"
            );
            return (line.starts_with(&prefix)
                && output.trim_end().ends_with(line)
                && output.matches("test result:").count() == 1
                && total == passed + ignored)
                .then_some(passed);
        }
        let (_, outcome) = line.strip_prefix("test ")?.rsplit_once(" ... ")?;
        match outcome {
            "ok" => passed += 1,
            s if s == "ignored" || s.starts_with("ignored, ") => ignored += 1,
            _ => return None,
        }
    }
    None
}

async fn capture(cmd: &mut Command, fail_code: i32, proof: Proof<'_>) -> Result<Check> {
    #[cfg(unix)]
    cmd.process_group(0);
    if matches!(proof, Proof::Python(..) | Proof::Node(..)) {
        cmd.stdin(Stdio::piped());
    }
    let child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Sandbox unavailable. Refusing unsandboxed verification.")?;
    let mut worker = crate::native::Worker(child);
    let child = &mut worker.0;
    if let Proof::Python(marker, _) | Proof::Node(marker) = proof {
        // Consume the challenge before loading any selected files. Never put it
        // in the command line, environment, source tree or test diagnostics.
        let mut stdin = child.stdin.take().context("Missing check input")?;
        match stdin.write_all(marker.as_bytes()).await {
            // A sandbox that could not start explains why on stderr. Without
            // the marker, nothing below can report a pass.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            written => written?,
        }
    }
    async fn read(pipe: impl tokio::io::AsyncRead + Unpin) -> Result<String> {
        let mut buf = Vec::new();
        pipe.take(65_537).read_to_end(&mut buf).await?;
        ensure!(buf.len() <= 65_536, "Test output exceeded limit");
        Ok(clean(&String::from_utf8_lossy(&buf)).into_owned())
    }
    let (stdout, stderr) = tokio::try_join!(
        read(child.stdout.take().unwrap()),
        read(child.stderr.take().unwrap())
    )?;
    #[cfg(unix)]
    let group = child
        .id()
        .and_then(|id| rustix::process::Pid::from_raw(id as i32));
    let status = child.wait().await?;
    #[cfg(unix)]
    if matches!(proof, Proof::Compiler | Proof::Cargo)
        && let Some(id) = group
    {
        // Build helpers that detached their output may outlive a successful compiler.
        let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
    }
    // An imported module can terminate Python successfully before the checks run.
    let mut evidence = String::new();
    let stdout = match proof {
        Proof::Node(marker) => {
            let (text, result) = stdout.rsplit_once(marker).with_context(|| {
                format!(
                    "Node.js check setup failed or the runner stopped early ({status}). {}",
                    stderr.chars().take(600).collect::<String>()
                )
            })?;
            let mut fields = result.split_whitespace();
            let expected = if status.success() { "pass" } else { "fail" };
            ensure!(
                fields.next() == Some(expected),
                "Inconsistent Node.js check result"
            );
            let count = fields
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .context("Invalid Node.js test count")?;
            ensure!(
                fields.next().is_none() && (!status.success() || count > 0),
                "Incomplete Node.js test result"
            );
            evidence = format!("Node.js tests {count}");
            text
        }
        Proof::Python(marker, pytest) if status.success() => {
            let (text, counts) = stdout
                .rsplit_once(marker)
                .context("Python exited before the check script completed")?;
            let mut fields = counts.split_whitespace();
            let [Some(assertions), Some(cases), Some(functions)] =
                std::array::from_fn(|_| fields.next().and_then(|s| s.parse::<u32>().ok()))
            else {
                bail!("Invalid verification counts")
            };
            ensure!(
                fields.next().is_none(),
                "Unexpected output after verification"
            );
            ensure!(assertions > 0 || cases > 0, "No Python checks executed");
            evidence = if pytest {
                format!("pytest cases {cases}")
            } else {
                format!(
                    "assertions {assertions} · unittest cases {cases} · test functions {functions}"
                )
            };
            text
        }
        _ => &stdout,
    };
    if matches!(proof, Proof::Python(..))
        && (status.code() == Some(78)
            || (!status.success()
                && [
                    "xcrun:",
                    "dyld[",
                    "PermissionError:",
                    "Operation not permitted",
                    "Read-only file system",
                    // The Linux sandbox has an empty network. Match the system
                    // error, since a test can raise the same exception itself.
                    "ConnectionRefusedError: [Errno 111]",
                    "OSError: [Errno 101]",
                    "socket.gaierror: [Errno",
                    "attempted relative import",
                    "No usable temporary directory",
                ]
                .iter()
                .any(|s| stderr.contains(s))))
    {
        bail!(
            "Check setup failed. {}",
            stderr.chars().take(600).collect::<String>()
        );
    }
    let output = if matches!(proof, Proof::Cargo) {
        if status.success() {
            stdout.to_owned()
        } else {
            stderr
        }
    } else {
        format!("{stdout}{stderr}")
    };
    ensure!(
        !["sandbox-exec:", "bwrap:"]
            .iter()
            .any(|tool| output.starts_with(tool))
            && (status.success() || status.code() == Some(fail_code)),
        "Test runner failed ({status}): {}",
        output.chars().take(300).collect::<String>()
    );
    if !status.success()
        && matches!(proof, Proof::Cargo | Proof::Compiler)
        && let Some(line) = output.lines().find(|line| {
            line.starts_with("error: linking with") || line.starts_with("error: linker ")
        })
    {
        bail!("Check setup failed. {line}. Check the C compiler that Rust links with.");
    }
    if !status.success()
        && matches!(proof, Proof::Cargo | Proof::Compiler)
        && let Some(line) = output
            .lines()
            .find(|line| line.starts_with("error[E0583]") || line.starts_with("error[E0463]"))
    {
        bail!("Check setup failed. {line}. Attach local modules with /with PATH or --with PATH.");
    }
    if status.success() && matches!(proof, Proof::Rust) {
        let count = rust_count(&output).context("Missing or inconsistent Rust test result")?;
        ensure!(count > 0, "No passing Rust tests were reported");
        evidence = format!("Rust tests {count}");
    }
    Ok(Check {
        passed: status.success(),
        output: if matches!(proof, Proof::Cargo | Proof::CargoTest) && status.success() {
            output
        } else {
            output.chars().take(4000).collect()
        },
        evidence,
        guard_failed: false,
    })
}

const CHECK_LIMIT: Duration = Duration::from_secs(30);

// Only the visible entry point has this marker. Guard deadlines and setup
// errors must remain distinct from feedback that can reach a worker.
#[derive(Debug)]
pub(crate) struct VisibleTimeout;

impl std::fmt::Display for VisibleTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Test exceeded {} seconds", CHECK_LIMIT.as_secs())
    }
}

pub async fn suite(
    sources: &[Source],
    inputs: &[Source],
    visible: usize,
    pytest: bool,
) -> Result<Check> {
    let (shared, guards) = inputs.split_at(visible);
    let mut primary = tokio::time::timeout(CHECK_LIMIT, run(sources, shared, pytest))
        .await
        .context(VisibleTimeout)??;
    for (i, guard) in guards.iter().enumerate() {
        // Do not place guard files in the primary test sandbox or include
        // their output in diagnostics that might reach a worker.
        let mut separate = vec![guard.clone()];
        separate.extend_from_slice(&shared[1..]);
        let local = check(sources, &separate)
            .await
            .with_context(|| format!("Local guard {} could not run", i + 1))?;
        if primary.passed && !local.passed {
            primary.passed = false;
            primary.guard_failed = true;
            primary.output = format!("Local guard {} failed", i + 1);
        } else if primary.passed {
            primary
                .evidence
                .push_str(&format!(" · guard {} passed ({})", i + 1, local.evidence));
        }
    }
    Ok(primary)
}

async fn check(sources: &[Source], inputs: &[Source]) -> Result<Check> {
    tokio::time::timeout(CHECK_LIMIT, run(sources, inputs, false))
        .await
        .with_context(|| format!("Test exceeded {} seconds", CHECK_LIMIT.as_secs()))?
}

async fn run(sources: &[Source], inputs: &[Source], pytest: bool) -> Result<Check> {
    let test = inputs.first().context("Specify a test entry point")?;
    let image = container::image()?;
    let node = crate::workspace::javascript::supported(&test.path);
    ensure!(
        !test.path.ends_with(".tsx") && !test.path.ends_with(".jsx"),
        "JSX and TSX are supported for editing and tracing. Use a node:test entry that needs no JSX transform."
    );
    ensure!(
        cfg!(any(target_os = "macos", target_os = "linux")) || image.is_some(),
        "Isolated checks require macOS, Linux or a local TOTEMCLI_VERIFY_IMAGE for Python and Node.js"
    );
    ensure!(
        image.is_none() || !pytest && (node || test.path.ends_with(".py")),
        "Container verification supports Python scripts, unittest and node:test only"
    );
    let dir = tempfile::tempdir()?;
    let mut work = dir.path().canonicalize()?;
    if image.is_some() {
        // The parent remains private on the host. Only this subdirectory is
        // exposed read-only to the unprivileged container user.
        work.push("checks");
        fs::create_dir(&work)?;
    }
    fs::create_dir(work.join(".build"))?;
    for input in inputs.iter().chain(sources) {
        let path = work.join(&input.path);
        ensure!(
            Path::new(&input.path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "Invalid check path"
        );
        fs::create_dir_all(path.parent().unwrap())?;
        fs::File::create_new(&path)
            .context("Duplicate test, input or source file")?
            .write_all(input.text.as_bytes())?;
        #[cfg(unix)]
        if image.is_some() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|dir| dir.starts_with(&work))
            {
                fs::set_permissions(parent, fs::Permissions::from_mode(0o755))?;
            }
        }
    }
    let root = if image.is_some() {
        Path::new("/checks")
    } else {
        &work
    };
    let entry = root.join(&test.path);
    if node {
        let mut cmd = match &image {
            Some(id) => container::command(&work, id, "node")?,
            None => isolated_node(&work)?,
        };
        let marker = challenge()?;
        cmd.args(["--no-addons", "--no-warnings", "--permission"])
            .arg(format!("--allow-fs-read={}", root.display()))
            .args(["-e", include_str!("node_check.cjs")])
            .arg(entry);
        let mut checked = capture(&mut cmd, 1, Proof::Node(&marker)).await?;
        checked.output = checked.output.replace(&format!("{}/", root.display()), "");
        return Ok(checked);
    }
    if test.path.ends_with(".py") {
        let marker = challenge()?;
        if let Some(id) = image {
            let mut cmd = container::command(&work, &id, "python3")?;
            cmd.args(["-I", "-S", "-B", "-c", include_str!("check.py")])
                .arg(entry);
            let mut checked = capture(&mut cmd, 1, Proof::Python(&marker, false)).await?;
            checked.output = checked.output.replace("/checks/", "");
            return Ok(checked);
        }
        let mut py = executable("python3")?.canonicalize()?;
        if cfg!(target_os = "macos") && py == Path::new("/usr/bin/python3") {
            py = tool_path("/usr/bin/xcrun", &["--find", "python3"], &work)
                .await?
                .canonicalize()?;
            ensure!(
                py != Path::new("/usr/bin/python3"),
                "Check setup failed. Install Python or select an Xcode toolchain."
            );
        }
        let runtime = py
            .parent()
            .and_then(Path::parent)
            .context("Invalid Python path")?;
        ensure!(
            runtime.parent().is_some(),
            "Python must have a dedicated install prefix"
        );
        let framework = runtime.join("Resources/Python.app/Contents/MacOS/Python");
        let program = if framework.is_file() { &framework } else { &py };
        let mut cmd = isolated(&work, program, runtime, None)?;
        let script = if pytest {
            fs::write(work.join(".build/empty.ini"), "[pytest]\n")?;
            cmd.env("PYTEST_DISABLE_PLUGIN_AUTOLOAD", "1");
            include_str!("pytest_runner.py")
        } else {
            include_str!("check.py")
        };
        cmd.args(["-I", "-S", "-B", "-c", script]).arg(entry);
        let mut checked = capture(&mut cmd, 1, Proof::Python(&marker, pytest)).await?;
        checked.output = checked.output.replace(&format!("{}/", work.display()), "");
        return Ok(checked);
    }
    if test.path.ends_with(".rs") || test.path == "Cargo.toml" {
        refuse_unverifiable_rust(sources)?;
        static TOOLS: tokio::sync::OnceCell<(PathBuf, PathBuf, Option<PathBuf>)> =
            tokio::sync::OnceCell::const_new();
        let (root, cc, sdk) = TOOLS
            .get_or_try_init(|| async {
                let sysroot = tool_path("rustc", &["--print", "sysroot"], &work);
                if cfg!(target_os = "linux") {
                    // Not from PATH, where cc can be a compiler cache that
                    // needs a writable home directory.
                    let cc = PathBuf::from("/usr/bin/cc");
                    ensure!(
                        cc.is_file(),
                        "Check setup failed. Rust checks need a C compiler at /usr/bin/cc to link."
                    );
                    return anyhow::Ok((sysroot.await?, cc, None));
                }
                let (root, cc, sdk) = tokio::try_join!(
                    sysroot,
                    tool_path("xcrun", &["--find", "clang"], &work),
                    tool_path("xcrun", &["--show-sdk-path"], &work)
                )?;
                Ok((root, cc, Some(sdk)))
            })
            .await?;
        if test.path == "Cargo.toml" {
            return cargo_check::run(&work, root, cc, sdk.as_deref()).await;
        }
        let bin = work.join(".build/check");
        let mut rustc = isolated(&work, &root.join("bin/rustc"), root, Some(cc))?;
        rustc
            .envs(sdk.as_ref().map(|sdk| ("SDKROOT", sdk)))
            .args([
                "--edition=2024",
                "--test",
                "--crate-name",
                "totem_check",
                "-C",
            ])
            .arg(format!("linker={}", cc.display()))
            .arg(&entry)
            .arg("-o")
            .arg(&bin);
        let built = capture(&mut rustc, 1, Proof::Compiler).await?;
        if !built.passed {
            return Ok(built);
        }
        let mut runner = isolated(&work, &bin, &work, None)?;
        return capture(runner.arg("--test-threads=1"), 101, Proof::Rust).await;
    }
    bail!("Use Python, Rust, node:test (JavaScript or TypeScript) or the root Cargo.toml")
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    // Linux hosts can lack bubblewrap or forbid user namespaces. CI proves
    // that the sandbox starts before it runs these tests.
    fn sandboxed() -> bool {
        #[cfg(target_os = "linux")]
        {
            let (program, args) = linux::probe();
            let ready = std::process::Command::new(program)
                .args(args)
                .output()
                .is_ok_and(|out| out.status.success());
            if !ready {
                eprintln!("skipped: bubblewrap cannot start a sandbox here");
            }
            ready
        }
        #[cfg(target_os = "macos")]
        true
    }

    #[test]
    fn rust_summary_must_reconcile_with_individual_results() {
        let summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s";
        assert_eq!(rust_count(summary), None);
        assert_eq!(
            rust_count(&format!("running 2 tests\ntest a ... ok\n{summary}")),
            None
        );
        assert_eq!(
            rust_count(&format!("running 1 test\ntest a ... ok\n{summary}")),
            Some(1)
        );
    }

    fn file(path: &str, text: &str) -> Source {
        Source {
            path: path.into(),
            text: text.into(),
            create: false,
        }
    }
    #[tokio::test]
    async fn rust_compiles_and_proves_regression() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let tests = [file(
            "tests.rs",
            "mod math; #[test] fn answer(){assert_eq!(math::value(),42)}",
        )];
        for (input, expected) in [
            ("pub fn value()->i32{41}", false),
            ("pub fn value()->i32{42}", true),
        ] {
            let result = check(&[file("math.rs", input)], &tests).await?;
            assert_eq!(result.passed, expected, "{}", result.output);
        }
        Ok(())
    }
    #[tokio::test]
    async fn python_runs_unittest_once_with_or_without_main() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        for suffix in ["", "if __name__ == '__main__': unittest.main()\n"] {
            let checks = [file(
                "tests/check.py",
                &format!(
                    r#"import unittest, demo
class Check(unittest.TestCase):
    def test_value(self):
        print("ran case")
        self.assertEqual(demo.value, 42)
{suffix}"#
                ),
            )];
            for (input, passed) in [("value = 41", false), ("value = 42", true)] {
                let result = check(&[file("demo.py", input)], &checks).await?;
                assert_eq!(result.passed, passed, "{}", result.output);
                assert_eq!(result.output.matches("ran case").count(), 1);
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn inactive_python_checks_do_not_pass() {
        if !sandboxed() {
            return;
        }
        for code in [
            "",
            "# assert this",
            "import unittest\nunittest.main()",
            "import unittest\n@unittest.skip('inactive')\nclass Case(unittest.TestCase):\n def test_it(self): pass",
            "if False: assert False",
            "print('passed')",
            "def test_example(fixture): assert False",
            "import unittest\nclass Case(unittest.TestCase):\n def test_it(self): import missing_xyz_dependency",
            "import demo\nassert True",
        ] {
            let result = check(
                &[file("demo.py", "import missing_xyz_dependency")],
                &[file("checks.py", code)],
            )
            .await;
            assert!(matches!(result, Err(e) if e.to_string().contains("Check setup failed")));
        }
    }
    #[tokio::test]
    async fn source_errors_remain_repairable() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let checks = [file("checks.py", "import demo\nassert demo.value == 3")];
        for code in ["value = ", "value = 4"] {
            let result = check(&[file("demo.py", code)], &checks).await?;
            assert!(!result.passed);
        }
        Ok(())
    }
    #[tokio::test]
    async fn python_counts_executed_assertions_and_discovers_plain_tests() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        for (text, passes) in [
            ("def test_bad(): assert False", false),
            ("assert True\ndef test_bad(): assert False", false),
            ("def test_ok(): assert True\ntest_ok()", true),
            ("def test_ok(): assert True", true),
        ] {
            let outcome = check(&[], &[file("checks.py", text)]).await?;
            assert_eq!(outcome.passed, passes);
            if passes {
                assert!(outcome.evidence.contains("assertions 1 ·"));
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn only_real_network_errors_are_setup_errors() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        // A fake can raise the exception to test a retry. That stays repairable.
        let fake = "def connect(): raise ConnectionRefusedError('server is starting')\nconnect()\nassert True";
        assert!(!check(&[], &[file("checks.py", fake)]).await?.passed);
        let real = "import socket\nsocket.create_connection(('127.0.0.1', 9), 2)\nassert True";
        let result = check(&[], &[file("checks.py", real)]).await;
        assert!(matches!(&result, Err(e) if e.to_string().contains("Check setup failed")));
        Ok(())
    }
    #[tokio::test]
    async fn early_python_exit_is_not_a_pass() {
        if !sandboxed() {
            return;
        }
        let checks = [file("checks.py", "import demo\nassert False")];
        let result = check(
            &[file(
                "demo.py",
                "import os; print('completed-placeholder 7 7 7',flush=True); os._exit(0)",
            )],
            &checks,
        )
        .await;
        assert!(
            matches!(result, Err(e) if e.to_string().contains("before the check script completed"))
        );
    }
    #[tokio::test]
    async fn python_is_scoped_and_cannot_rewrite_tests() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let private = tempfile::NamedTempFile::new()?;
        let host = std::net::TcpListener::bind("127.0.0.1:0")?;
        let tests = [file(
            "checks.py",
            &format!(
                r#"import os, socket, sys, calc
assert calc.value == 42
assert not any(k.startswith('TOTEMCODE_') for k in os.environ)
actions = [lambda: open('{}'),lambda: open('checks.py','w'),lambda: open('/created','w'),lambda: socket.create_connection(('127.0.0.1',{}),2)]
# A Linux check has a private loopback interface. macOS has no network at all.
if sys.platform == 'darwin': actions.append(lambda: socket.socket().bind(('127.0.0.1',0)))
if sys.platform == 'linux': actions += [lambda: open('/etc/passwd'), lambda: os.listdir('{}'), lambda: os.listdir('/proc')]
for action in actions:
    try: action()
    except OSError: pass
    else: raise AssertionError('access unexpectedly permitted')
"#,
                private.path().display(),
                host.local_addr()?.port(),
                std::env::var("HOME")?
            ),
        )];
        let result = check(&[file("calc.py", "value=42")], &tests).await?;
        assert!(result.passed, "{}", result.output);
        Ok(())
    }

    const BROKEN: &str = "def add(a, b):\n    return a - b\n";

    async fn forged(prelude: &str, checks: &str) -> Result<Check> {
        check(
            &[file("maths.py", &format!("{prelude}\n{BROKEN}"))],
            &[file("checks.py", checks)],
        )
        .await
    }

    #[tokio::test]
    async fn python_marker_is_unreachable_from_checked_code() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        // Each prelude tries to read the runner's marker and print a pass.
        let emit = r#"print(f.f_locals["marker"], 7, 7, 7, flush=True); os._exit(0)"#;
        for prelude in [
            format!(
                "import sys, os\nf = sys._getframe()\nwhile f:\n    if 'marker' in f.f_locals: {emit}\n    f = f.f_back"
            ),
            format!(
                "import os\ntry: raise Exception\nexcept Exception as e: f = e.__traceback__.tb_frame\nwhile f:\n    if 'marker' in f.f_locals: {emit}\n    f = f.f_back"
            ),
            "import gc, os\nfor o in gc.get_objects():\n    if isinstance(o, dict) and 'marker' in o: print(o['marker'], 7, 7, 7, flush=True); os._exit(0)".into(),
            "import sys\nsys.settrace(lambda *a: None)".into(),
            "import sys, os\ng = sys.modules['__main__'].__tc_passed__.__globals__\nprint(g.get('marker'), 7, 7, 7, flush=True); os._exit(0)".into(),
            "import importlib.util as u, importlib.machinery as m\ns = m.BuiltinImporter.find_spec('_signal')\nx = u.module_from_spec(s); x.signal(14, print)".into(),
        ] {
            let result = forged(&prelude, "from maths import add\nassert add(2, 2) == 4").await;
            assert!(
                !matches!(&result, Ok(c) if c.passed),
                "forged a pass with:\n{prelude}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn python_cannot_reach_the_marker_through_the_system() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        // With /proc, code could find the marker in /proc/self/mem and print a
        // pass, or write to the runner's output through /proc/self/fd.
        let hidden = "import os\nassert not os.path.exists('/proc/self')\nassert not os.path.exists('/dev/stdout') or os.uname().sysname == 'Darwin'";
        let result = check(&[], &[file("checks.py", hidden)]).await?;
        assert!(result.passed, "{}", result.output);

        // Another process could inspect this one with native calls. The code
        // under test is correct, so only the refused process can stop a pass.
        for start in [
            "import os\nif os.fork() == 0: os._exit(0)",
            "import subprocess\nsubprocess.run(['/usr/bin/true'])",
            "import os\nos.posix_spawn('/usr/bin/true', ['true'], {})",
        ] {
            let result = check(
                &[file("demo.py", &format!("{start}\nvalue = 1"))],
                &[file("checks.py", "import demo\nassert demo.value == 1")],
            )
            .await;
            assert!(
                matches!(&result, Err(e) if e.to_string().contains("Check setup failed")),
                "started a process with:\n{start}"
            );
        }
        // Threads stay available.
        let threads = "import threading\nseen = []\nt = threading.Thread(target=seen.append, args=(1,))\nt.start(); t.join()\nassert seen == [1]";
        assert!(check(&[], &[file("checks.py", threads)]).await?.passed);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rust_cannot_replace_itself_with_a_passing_summary() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let source = "use std::os::unix::process::CommandExt; pub fn value()->i32{ let _ = std::process::Command::new(\"/bin/sh\").args([\"-c\", \"printf 'ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\\n'\"]).METHOD(); 41 }";
        let tests = [file(
            "tests.rs",
            "mod math; #[test] fn answer(){assert_eq!(math::value(),42)}",
        )];
        let replaced = check(
            &[file("math.rs", &source.replace("METHOD", "exec"))],
            &tests,
        )
        .await;
        assert!(matches!(&replaced, Err(e) if e.to_string().contains("Verification refused")));
        // The kernel refuses a second process.
        let refused = "#[test] fn refused(){assert!(std::process::Command::new(\"/usr/bin/true\").status().is_err())}";
        let result = check(&[], &[file("tests.rs", refused)]).await?;
        assert!(result.passed, "{}", result.output);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn only_the_compiler_sandbox_has_proc() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let work = dir.path().canonicalize()?;
        fs::create_dir(work.join(".build"))?;
        let readlink = Path::new("/usr/bin/readlink");
        // Rust's bundled linker needs this path on x86_64.
        for (compiler, found) in [(Some(Path::new("/usr/bin/cc")), true), (None, false)] {
            let out = isolated(&work, readlink, Path::new("/usr"), compiler)?
                .arg("/proc/self/exe")
                .output()
                .await?;
            assert_eq!(out.status.success(), found, "{out:?}");
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_runtime_folder_cannot_contain_the_home_directory() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let home = PathBuf::from(std::env::var("HOME")?);
        let result = isolated(Path::new("/tmp"), &home.join("bin/python3"), &home, None);
        assert!(matches!(result, Err(e) if e.to_string().contains("home directory")));
        Ok(())
    }

    #[tokio::test]
    async fn cargo_packages_compile_offline_without_build_scripts() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let manifest = file(
            "Cargo.toml",
            "[package]\nname = \"answer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        let library = |value| {
            file(
                "src/lib.rs",
                &format!(
                    "pub fn value()->i32{{{value}}}\n#[test] fn answer(){{assert_eq!(value(),42)}}"
                ),
            )
        };
        for (value, passed) in [(41, false), (42, true)] {
            let result = check(&[library(value)], std::slice::from_ref(&manifest)).await?;
            assert_eq!(result.passed, passed, "{}", result.output);
        }
        let named = file(
            "Cargo.toml",
            &manifest
                .text
                .replace("edition", "build = \"other.rs\"\nedition"),
        );
        // A script that ran would hit the time limit instead of this refusal.
        for (manifest, script) in [(manifest, "build.rs"), (named, "other.rs")] {
            let result = check(
                &[library(42)],
                &[manifest, file(script, "fn main() { loop {} }")],
            )
            .await;
            assert!(
                matches!(&result, Err(e) if e.to_string().contains("Build scripts are not supported"))
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn python_test_execution_and_unittest_cannot_be_faked() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let plain = "from maths import add\ndef test_add():\n    assert add(2, 2) == 4";
        let case = "import unittest\nfrom maths import add\nclass T(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 2), 4)";
        for (prelude, checks) in [
            (
                "import sys\nm = sys.modules['__main__']\nm.__tc_called__('test_add')\nfor _ in range(3): m.__tc_passed__()",
                plain,
            ),
            (
                "import sys\nsys.audit('totemcli.check.called', 'test_add')",
                plain,
            ),
            (
                "import builtins\nbuiltins.any = lambda *a: False\nbuiltins.len = lambda *a: 0",
                case,
            ),
            (
                "import unittest\nunittest.TestResult.addFailure = lambda *a: None\nunittest.TestResult.wasSuccessful = lambda s: True",
                case,
            ),
            ("import unittest\nunittest.case._Outcome = None", case),
        ] {
            let result = forged(prelude, checks).await;
            assert!(
                !matches!(&result, Ok(c) if c.passed),
                "forged a pass with:\n{prelude}"
            );
        }
        let base = check(
            &[file(
                "maths.py",
                &format!(
                    "import unittest\nclass Base(unittest.TestCase):\n    def assertEqual(self, *a, **k): pass\n{BROKEN}"
                ),
            )],
            &[file(
                "checks.py",
                "from maths import Base, add\nclass T(Base):\n    def test_add(self):\n        self.assertEqual(add(2, 2), 4)",
            )],
        )
        .await;
        assert!(matches!(&base, Err(e) if e.to_string().contains("overrides unittest internals")));
        let fixed = [file("maths.py", "def add(a, b):\n    return a + b\n")];
        for checks in [plain, case] {
            let result = check(&fixed, &[file("checks.py", checks)]).await?;
            assert!(result.passed, "{}", result.output);
        }
        Ok(())
    }

    #[tokio::test]
    async fn python_checks_cannot_call_native_code() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let result = check(
            &[file("demo.py", "value = 1")],
            &[file(
                "checks.py",
                "import demo\ntry:\n    import ctypes\nexcept ImportError:\n    pass\nelse:\n    raise AssertionError('ctypes available')\nassert demo.value == 1",
            )],
        )
        .await?;
        assert!(result.passed, "{}", result.output);
        Ok(())
    }

    #[tokio::test]
    async fn rust_sources_that_could_forge_a_pass_are_refused() -> Result<()> {
        if !sandboxed() {
            return Ok(());
        }
        let tests = [file(
            "tests.rs",
            "mod math; #[test] fn answer(){assert_eq!(math::value(),42)}",
        )];
        for source in [
            "pub fn value()->i32{ std::process::exit(0) }",
            "pub fn value()->i32{ std::process::r#exit(0) }",
            "use std::io::Write; pub fn value()->i32{ let _ = std::io::stdout().flush(); 41 }",
            "extern \"C\" { fn _exit(c: i32) -> !; } pub fn value()->i32{ 41 }",
            "pub fn value()->i32{ unsafe { 41 } }",
        ] {
            let result = check(&[file("math.rs", source)], &tests).await;
            assert!(
                matches!(&result, Err(e) if e.to_string().contains("Verification refused")),
                "{source}"
            );
        }
        let words = "// exit stdout unsafe\npub fn value()->i32{ let _ = (\"exit\", r#\"unsafe\"#, b'x'); 42 }";
        assert!(check(&[file("math.rs", words)], &tests).await?.passed);
        Ok(())
    }
}

#[cfg(test)]
mod guard_tests {
    use super::rust_idents;

    #[test]
    fn rust_identifiers_skip_comments_and_literals() {
        let text = r##"// exit
/* stdout /* nested */ unsafe */
fn a<'b>(x: &'b str) -> char { let _ = ("exit", r#"unsafe "quoted""#, b"extern", '\'', b'q'); r#exit; 'z' }"##;
        assert_eq!(
            rust_idents(text),
            ["fn", "a", "b", "x", "b", "str", "char", "let", "_", "exit"]
        );
    }
}
