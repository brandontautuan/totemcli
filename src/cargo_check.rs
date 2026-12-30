//! Compile the selected package offline. Run each test binary in the stricter
//! runtime sandbox, with no compiler permissions and no writable build folder.
use super::{Check, Proof, capture, isolated};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

const BUILD_SCRIPT: &str =
    "Cargo setup failed. Build scripts are not supported in isolated checks.";

pub(super) async fn run(work: &Path, root: &Path, cc: &Path, sdk: Option<&Path>) -> Result<Check> {
    let build = work.join(".build");
    let target = build.join("target");
    let locked = work.join("Cargo.lock").is_file();
    if cfg!(target_os = "linux") && !locked {
        // Cargo writes this file. bubblewrap can only make an existing one
        // writable while the rest of the folder stays read-only.
        std::fs::File::create_new(work.join("Cargo.lock"))?;
    }
    let command = |args: &[&str]| -> Result<_> {
        let mut cargo = isolated(work, &root.join("bin/cargo"), root, Some(cc))?;
        cargo
            .envs(sdk.map(|sdk| ("SDKROOT", sdk)))
            .env("RUSTC", root.join("bin/rustc"))
            .env("CARGO_HOME", build.join("home"))
            .env("CARGO_INCREMENTAL", "0")
            .env(
                "CARGO_ENCODED_RUSTFLAGS",
                format!("-Clinker={}", cc.display()),
            )
            .args(args)
            .arg("--offline");
        if locked {
            cargo.arg("--locked");
        }
        Ok(cargo)
    };
    // A build script could change what Cargo reports or builds. Read the
    // manifests, including those of path dependencies, before anything runs.
    let listed = capture(
        &mut command(&["metadata", "--format-version=1"])?,
        101,
        Proof::Cargo,
    )
    .await?;
    ensure!(
        listed.passed,
        "Cargo setup failed. Select a self-contained package and its modules. {}",
        listed.output
    );
    let metadata: Value = serde_json::from_str(&listed.output)?;
    let packages = metadata["packages"]
        .as_array()
        .context("Missing Cargo packages")?;
    for target in packages
        .iter()
        .filter_map(|p| p["targets"].as_array())
        .flatten()
    {
        let kinds = target["kind"]
            .as_array()
            .context("Missing Cargo target kind")?;
        ensure!(
            !kinds.iter().any(|kind| kind == "custom-build"),
            BUILD_SCRIPT
        );
    }
    let mut cargo = command(&[
        "test",
        "--no-run",
        "--tests",
        "--message-format=json-render-diagnostics",
    ])?;
    cargo.arg("--target-dir").arg(&target);
    let compiled = capture(&mut cargo, 101, Proof::Cargo).await?;
    if !compiled.passed {
        ensure!(
            compiled.output.contains("error[E")
                || compiled
                    .output
                    .lines()
                    .any(|line| line.contains("--> ") && line.contains(".rs:")),
            "Cargo setup failed. Select a self-contained package and its modules. {}",
            compiled.output
        );
        return Ok(compiled);
    }
    let mut binaries = BTreeSet::new();
    for line in compiled.output.lines() {
        let event: Value = serde_json::from_str(line)?;
        // The manifests listed none. Stop if one ran anyway.
        ensure!(event["reason"] != "build-script-executed", BUILD_SCRIPT);
        if event["reason"] == "compiler-artifact"
            && event["profile"]["test"] == true
            && let Some(path) = event["executable"].as_str()
        {
            let bin = Path::new(path).canonicalize()?;
            ensure!(
                bin.starts_with(&target) && bin.is_file(),
                "Unexpected Cargo executable path"
            );
            binaries.insert(bin);
        }
    }
    ensure!(
        !binaries.is_empty() && binaries.len() <= 16,
        "Expected one to sixteen Cargo test binaries."
    );
    let mut total = 0;
    for bin in binaries {
        let mut runner = isolated(work, &bin, work, None)?;
        let outcome = capture(runner.arg("--test-threads=1"), 101, Proof::CargoTest).await?;
        if !outcome.passed {
            return Ok(outcome);
        }
        total += super::rust_count(&outcome.output).context("Missing Rust test result")?;
    }
    ensure!(total > 0, "No active Cargo tests passed");
    Ok(Check {
        passed: true,
        evidence: format!("Cargo tests {total}"),
        output: String::new(),
        guard_failed: false,
    })
}
