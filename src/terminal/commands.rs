//! Local command discovery. Build this index once from the CLI's help text.
//! The index never reads the project, history, installed workers or credentials.
use crate::HELP;
use std::{fmt::Write, sync::LazyLock};
use totemcli::fit;

pub(super) struct Command {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    terms: String,
}

const GROUPS: &[(&str, &str)] = &[
    (
        "Files",
        "/find /open /add /create /close /image /trace /project",
    ),
    ("Edits", "/edit /diff /check /apply /discard /recover /pick"),
    ("Tests", "/test /pytest /with /guard /plan /fix /solve"),
    (
        "Workers",
        "/model /models /connect /disconnect /backup /switch /pool /fallback",
    ),
    (
        "Agents",
        "/agent /agents /route /summon /team /race /swarm /jobs /stop",
    ),
    ("Tools", "/mcp /tools /computer /update"),
    (
        "Memory",
        "/goal /memory /remember /decision /replace /forget /compact /context",
    ),
    (
        "Session",
        "/status /settings /permissions /default /sessions /clear /help /quit",
    ),
];

const DESCRIPTION: usize = "  /check [pending] ".len();

// Keep --help, /help all and the local command search on the same policy.
pub(crate) fn reference() -> &'static str {
    if !crate::workspace::preview_only() {
        return HELP;
    }
    static PREVIEW: LazyLock<String> = LazyLock::new(|| {
        let mut out = String::new();
        for row in HELP.lines() {
            let usage = row.get(..DESCRIPTION).unwrap_or("");
            let text = match usage.trim() {
                "/settings" => "Change model, agent, context and backup",
                "/permissions" => "Preview only · patch writes locked for this process",
                "Shift+Tab" => "Disabled in preview mode",
                "/edit TASK" => "Propose changes without writing to the selected files",
                "/apply" => "Disabled in this process · /diff to review",
                "/recover" => "Inspect an interrupted edit with status or diff",
                _ => {
                    writeln!(out, "{row}").unwrap();
                    continue;
                }
            };
            writeln!(out, "{usage}{text}").unwrap();
        }
        out
    });
    PREVIEW.trim_end()
}

static INDEX: LazyLock<Vec<Command>> = LazyLock::new(|| {
    reference()
        .lines()
        .filter(|row| row.starts_with("  /"))
        .filter_map(|row| {
            let (usage, description) = row.split_at_checked(DESCRIPTION)?;
            let usage = usage.trim();
            // Preserve literal subcommands so "clear chat" never expands to "clear".
            let name = match usage {
                "/clear chat" | "/swarm auto" => usage,
                _ => usage.split_whitespace().next().unwrap(),
            };
            let description = if name == "/help" {
                "Browse by task · /help WORD to filter · /help all for details"
            } else {
                description
            };
            let aliases = match name {
                "/quit" => "leave exit",
                "/permissions" => "write mode ask first preview only",
                "/open" => "attach source",
                "/diff" => "preview changes patch",
                "/discard" => "cancel pending edit",
                "/sessions" => "history resume",
                "/recover" => "undo interrupted write",
                "/settings" => "preferences",
                "/solve" => "test failing regression repair",
                "/help" => "search commands",
                _ => "",
            };
            let terms = format!("{usage} {description} {aliases}").to_ascii_lowercase();
            Some(Command {
                name,
                usage,
                description,
                terms,
            })
        })
        .collect()
});

pub(super) fn names() -> impl Iterator<Item = &'static str> {
    INDEX.iter().map(|cmd| cmd.name)
}

pub(super) fn eligible(line: &str) -> bool {
    line.starts_with('/')
        && line.len() <= 256
        && (!line.contains(char::is_whitespace)
            || (line.starts_with("/?") && !line.contains(char::is_control)))
}

pub(super) fn matches(line: &str) -> Vec<&'static Command> {
    if !eligible(line) {
        return Vec::new();
    }
    if let Some(query) = line.strip_prefix("/?") {
        return search(query);
    }
    let mut result: Vec<_> = INDEX
        .iter()
        .filter(|cmd| cmd.name.starts_with(line))
        .collect();
    result.sort_by_key(|cmd| cmd.name != line);
    result
}

fn search(query: &str) -> Vec<&'static Command> {
    if query.len() > 256 || query.contains(char::is_control) {
        return Vec::new();
    }
    let query = query.trim().trim_start_matches('/').to_ascii_lowercase();
    let terms: Vec<_> = query.split_whitespace().collect();
    let mut result: Vec<_> = INDEX
        .iter()
        .filter(|cmd| {
            terms.iter().all(|word| {
                cmd.name.contains(word)
                    || cmd
                        .terms
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|token| token.starts_with(word))
            })
        })
        .collect();
    result.sort_by_key(|cmd| {
        let name = &cmd.name[1..];
        (
            name != query,
            !name.starts_with(&query),
            !terms.contains(&name),
            !terms.iter().any(|word| name.starts_with(word)),
            !name.contains(&query),
        )
    });
    result
}

pub(crate) fn help(query: &str) {
    if query == "all" {
        println!("{}", reference());
        return;
    }
    print!("{}", guide(query, totemcli::columns(), totemcli::styled()));
}

fn guide(query: &str, columns: usize, styled: bool) -> String {
    let (accent, reset) = if styled {
        ("\x1b[1;36m", "\x1b[0m")
    } else {
        ("", "")
    };
    let room = columns.saturating_sub(3);
    let mut out = String::new();
    if !query.is_empty() {
        let matches = search(query);
        if matches.is_empty() {
            return "  No matches. Try /help.\n".into();
        }
        for cmd in matches {
            if columns >= 60 {
                writeln!(
                    out,
                    "  {accent}{:<17}{reset} {}",
                    cmd.usage,
                    fit(cmd.description, room.saturating_sub(18))
                )
                .unwrap();
            } else {
                writeln!(
                    out,
                    "  {accent}{}{reset}\n    {}",
                    cmd.usage,
                    fit(cmd.description, room.saturating_sub(2))
                )
                .unwrap();
            }
        }
        return out;
    }
    writeln!(
        out,
        "  {accent}Commands{reset}  {}",
        fit(
            if columns >= 64 {
                "/? search   /help WORD   /help all"
            } else {
                "/? search"
            },
            room.saturating_sub(10)
        )
    )
    .unwrap();
    for &(group, commands) in GROUPS {
        write!(out, "  {accent}{group:<9}{reset}").unwrap();
        let mut used = 9;
        for cmd in commands.split_whitespace() {
            if used > 9 {
                if used + 1 + cmd.len() > room {
                    out.push_str("\n           ");
                    used = 9;
                } else {
                    out.push(' ');
                    used += 1;
                }
            }
            out.push_str(cmd);
            used += cmd.len();
        }
        out.push('\n');
    }
    out.push('\n');
    for (a, b) in [
        (
            if crate::workspace::preview_only() {
                "Preview only  edits locked"
            } else {
                "Shift+Tab  edit permissions"
            },
            "Ctrl+V  paste image",
        ),
        ("Esc twice  clear draft", "Ctrl+C twice  exit"),
    ] {
        if columns < 55 {
            writeln!(out, "  {a}\n  {b}").unwrap();
        } else {
            writeln!(out, "  {a:<31}{b}").unwrap();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn catalog_covers_help_and_preserves_subcommands() {
        let actual: BTreeSet<_> = names()
            .map(|n| n.split_whitespace().next().unwrap())
            .collect();
        let listed: BTreeSet<_> = GROUPS
            .iter()
            .flat_map(|(_, commands)| commands.split_whitespace())
            .collect();
        assert_eq!(actual, listed);
        assert_eq!(
            INDEX.len(),
            HELP.lines().filter(|row| row.starts_with("  /")).count()
        );
        assert!(!matches("/?test").iter().any(|cmd| cmd.name == "/jobs"));
        assert_eq!(names().collect::<BTreeSet<_>>().len(), INDEX.len());
        assert!(
            INDEX
                .iter()
                .all(|cmd| !cmd.description.is_empty() && !cmd.description.starts_with(' '))
        );
        for name in ["/clear", "/swarm", "/check"] {
            assert_eq!(matches(name)[0].name, name);
        }
        assert_eq!(matches("/?clear chat")[0].name, "/clear chat");
        assert_eq!(matches("/?swarm auto")[0].name, "/swarm auto");
    }

    #[test]
    fn search_is_local_order_independent_and_bounded() {
        for (query, expected) in [
            ("/? TEST pending", "/check"),
            ("/?check pending", "/check"),
            ("/?pending check", "/check"),
            ("/?source attach", "/open"),
            ("/?backup", "/backup"),
            ("/?Write mode", "/permissions"),
        ] {
            assert_eq!(matches(query)[0].name, expected);
        }
        for query in [
            "/?no-such-keyword",
            "/?a\nb",
            "hello",
            "/edit test",
            &"/?".repeat(160),
        ] {
            assert!(matches(query).is_empty());
        }
        assert!(
            matches("/sta")
                .iter()
                .all(|cmd| cmd.name.starts_with("/sta"))
        );
        for cols in 32..=130 {
            for query in ["", "edit", "test"] {
                let text = guide(query, cols, false);
                assert!(!text.contains('\x1b'));
                assert!(text.lines().all(|l| l.width() < cols), "{cols}: {text}");
            }
        }
    }
}
