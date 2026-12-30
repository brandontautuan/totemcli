//! Show where two patches that passed the same Python check behave differently.
//! Display only. This never accepts, rejects or ranks a patch, and the result is
//! not part of a model request.
use super::*;

const LIMIT: Duration = Duration::from_secs(8);

#[derive(serde::Deserialize)]
pub struct Difference {
    tried: usize,
    differing: usize,
    example: Option<Example>,
}

#[derive(serde::Deserialize)]
struct Example {
    call: String,
    left: String,
    right: String,
    // Zero, negative or empty, and unlike anything in the check.
    unusual: bool,
}

impl Difference {
    pub fn lines(&self, left: &str, right: &str) -> Vec<String> {
        let Some(found) = &self.example else {
            return match (self.tried, self.differing) {
                (0, _) => vec![],
                (tried, 0) => vec![format!("Same results on {tried} nearby inputs")],
                (tried, n) => vec![format!("They disagree on {n} of {tried} nearby inputs")],
            };
        };
        let on = if found.unusual {
            "only on unusual input, such as"
        } else {
            "on"
        };
        // Project code produced these values. Drop terminal control characters.
        vec![
            format!("They disagree {on} {}", clean(&found.call)),
            format!(
                "@{left} {} · @{right} {}",
                clean(&found.left),
                clean(&found.right)
            ),
            "Add the right answer to your check, then run it again.".into(),
        ]
    }
}

/// Run both versions on the calls in the visible check and on inputs near them.
/// `None` when the check is not plain Python. Leave local guards out of `inputs`.
pub async fn between(
    left: &[Source],
    right: &[Source],
    inputs: &[Source],
) -> Result<Option<Difference>> {
    let Some(test) = inputs.first().filter(|test| test.path.ends_with(".py")) else {
        return Ok(None);
    };
    tokio::time::timeout(LIMIT, compare(left, right, inputs, test))
        .await
        .context("Comparison timed out")?
        .map(Some)
}

async fn compare(
    left: &[Source],
    right: &[Source],
    inputs: &[Source],
    test: &Source,
) -> Result<Difference> {
    let image = container::image()?;
    let dir = tempfile::tempdir()?;
    let mut work = dir.path().canonicalize()?;
    if image.is_some() {
        work.push("checks");
        fs::create_dir(&work)?;
    }
    fs::create_dir(work.join(".build"))?;
    for (name, sources) in [("left", left), ("right", right)] {
        stage(
            &work,
            &work.join(name),
            inputs.iter().chain(sources),
            image.is_some(),
        )?;
    }
    let root = if image.is_some() {
        Path::new("/checks")
    } else {
        &work
    };
    let changed: Vec<_> = left.iter().map(|source| &source.path).collect();
    let marker = challenge()?;
    let mut cmd = python(&work, image.as_deref()).await?;
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd
        .args(["-I", "-S", "-B", "-c", include_str!("differ.py")])
        .arg(serde_json::to_string(&changed)?)
        .arg(root.join("left"))
        .arg(root.join("right"))
        .arg(&test.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Sandbox unavailable")?;
    let mut worker = crate::native::Worker(child);
    let child = &mut worker.0;
    child
        .stdin
        .take()
        .context("Missing comparison input")?
        .write_all(marker.as_bytes())
        .await?;
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .context("Missing comparison output")?
        .take(16_384)
        .read_to_end(&mut output)
        .await?;
    let output = String::from_utf8_lossy(&output);
    let (_, report) = output
        .rsplit_once(&marker)
        .context("Comparison did not finish")?;
    serde_json::from_str(report).context("Invalid comparison result")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_difference_names_the_input_and_both_answers() {
        let shown = |report| {
            let report: Difference = serde_json::from_value(report).unwrap();
            report.lines("early", "later")
        };
        let mut example = json!({"call":"gap(6, 1)", "left":"returns -5",
            "right":"returns \u{1b}5", "unusual":false});
        let found = shown(json!({"tried":9, "differing":2, "example":example}));
        assert_eq!(found[0], "They disagree on gap(6, 1)");
        assert_eq!(found[1], "@early returns -5 · @later returns 5");
        example["unusual"] = json!(true);
        let found = shown(json!({"tried":9, "differing":2, "example":example}));
        assert_eq!(
            found[0],
            "They disagree only on unusual input, such as gap(6, 1)"
        );
        let same = shown(json!({"tried":9, "differing":0, "example":null}));
        assert_eq!(same, ["Same results on 9 nearby inputs"]);
        let none = shown(json!({"tried":0, "differing":0, "example":null}));
        assert!(none.is_empty());
    }
}
