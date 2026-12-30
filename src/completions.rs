//! Prints completion scripts for `totemcli --completions SHELL`.
//!
//! Options, value names and descriptions come from the `HELP` text, so a new
//! option is described once. Fixed words that can follow an option live in
//! `MODES` and `values`. The scripts are static. Pressing Tab never starts
//! TotemCLI, reads the project or uses the network.

use crate::{HELP, native::Adapter};
use anyhow::{Result, bail};

pub const USAGE: &str = "Use --completions on its own with bash, zsh or fish.";

/// Modes the parser accepts only as the first word, with the words that can follow.
const MODES: &[(&str, &str)] = &[
    ("--capabilities", ""),
    ("--completions", "bash zsh fish"),
    ("--computer", "doctor apps state mcp"),
    ("--recover", "status diff finish undo keep"),
    ("--sessions", ""),
    ("doctor", "--help"),
];

/// Fixed values for options. Some also accept a name that only the user knows.
fn values() -> [(&'static str, String); 4] {
    [
        ("--agent", "solo auto".into()),
        ("--backup", "auto off".into()),
        ("--context", "lean balanced deep".into()),
        ("--model", Adapter::ALL.map(Adapter::id).join(" ")),
    ]
}

/// One row of `HELP`, such as `  --file PATH      Select the source file`.
struct Entry {
    short: &'static str,
    name: &'static str,
    value: &'static str,
    about: &'static str,
}

impl Entry {
    fn is_mode(&self) -> bool {
        MODES.iter().any(|(name, _)| *name == self.name)
    }

    /// TASK is the prompt that comes after an option, not a value of that option.
    fn takes_value(&self) -> bool {
        !self.is_mode() && !matches!(self.value, "" | "TASK")
    }

    fn takes_path(&self) -> bool {
        self.value == "PATH"
    }
}

/// Read the command-line rows. A blank line separates them from slash commands.
fn entries() -> Vec<Entry> {
    HELP.lines()
        .skip(1)
        .take_while(|line| !line.is_empty())
        .filter_map(|line| {
            let row = line.strip_prefix("  ")?;
            // Deeper indentation continues the description above.
            if row.starts_with(' ') {
                return None;
            }
            let (usage, about) = row.split_once("  ")?;
            let (short, usage) = usage.split_once(", ").unwrap_or(("", usage));
            let (name, value) = usage.split_once(' ').unwrap_or((usage, ""));
            Some(Entry {
                short,
                name,
                value,
                about: about.trim_start(),
            })
        })
        .collect()
}

pub fn script(shell: &str) -> Result<String> {
    let entries = entries();
    Ok(match shell {
        "bash" => bash(&entries),
        "zsh" => zsh(&entries),
        "fish" => fish(&entries),
        _ => bail!(USAGE),
    })
}

fn names<'a>(entries: impl Iterator<Item = &'a Entry>, separator: &str) -> String {
    entries.map(|e| e.name).collect::<Vec<_>>().join(separator)
}

/// Quote for Bash and Zsh, where a single-quoted string cannot contain a quote.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn quote_fish(text: &str) -> String {
    format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'"))
}

/// Write one `case` branch per row, leaving out rows with nothing to offer.
fn branches(
    rows: &[(&str, impl AsRef<str>)],
    indent: &str,
    action: impl Fn(&str) -> String,
) -> String {
    rows.iter()
        .map(|(name, words)| (name, words.as_ref()))
        .filter(|(_, words)| !words.is_empty())
        .map(|(name, words)| format!("{indent}{name}) {} ;;", action(words)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fill the lists that the Bash and Zsh templates share.
fn fill(template: &str, entries: &[Entry]) -> String {
    let list = |keep: fn(&Entry) -> bool| names(entries.iter().filter(|e| keep(e)), "|");
    template
        .replace("@MODES@", &list(Entry::is_mode))
        .replace("@WITH_VALUE@", &list(Entry::takes_value))
        .replace("@WITH_PATH@", &list(Entry::takes_path))
}

// The shell code below also has to run on the Bash 3.2 that ships with macOS,
// without the bash-completion package. It has no `compopt`, so file completion
// is the default and newer versions turn it off where a path makes no sense.
const BASH: &str = r#"# Bash completion for TotemCLI, printed by `totemcli --completions bash`.
_totemcli() {
    local line=${COMP_LINE:0:COMP_POINT} flag= words= word i=1
    local cur=${line##*[[:space:]]}
    COMPREPLY=()
    # Newer versions also ask about a redirect target. Leave those as files.
    [[ ${COMP_WORDS[COMP_CWORD-1]} == *[\<\>] ]] && return
    if ((COMP_CWORD == 1)); then
        words='@ALL@'
    else
        case ${COMP_WORDS[1]} in
            @MODES@)
                if ((COMP_CWORD == 2)); then
                    case ${COMP_WORDS[1]} in
@MODE_WORDS@
                    esac
                elif [[ "${COMP_WORDS[1]} ${COMP_WORDS[2]}" == '--computer mcp' ]]; then
                    ((COMP_CWORD == 3)) && words=--app
                    ((COMP_CWORD > 4)) && words='--allow-actions --allow-images'
                fi
                ;;
            *)
                # Skip values, so `--goal --file` is not read as --file.
                while ((i < COMP_CWORD)); do
                    case ${COMP_WORDS[i]} in
                        --) flag=--; break ;;
                        @WITH_VALUE@) flag=${COMP_WORDS[i]}; ((i += 2)) ;;
                        # Bash 4 and newer split cli:claude into three words.
                        :) ((i += 2)) ;;
                        *) flag=; ((i += 1)) ;;
                    esac
                done
                if ((i > COMP_CWORD)) || [[ $flag == -- || ${COMP_WORDS[COMP_CWORD]} == : ]]; then
                    case $flag in
                        @WITH_PATH@) return ;;
@VALUES@
                    esac
                else
                    words='@OPTIONS@'
                fi
                ;;
        esac
    fi
    # Readline replaces only the text after a colon.
    local typed=
    [[ $COMP_WORDBREAKS == *:* ]] && typed=${cur%"${cur##*:}"}
    for word in $(compgen -W "$words" -- "$cur"); do
        COMPREPLY+=("${word#"$typed"}")
    done
    compopt +o default 2>/dev/null
    return 0
}
complete -o default -F _totemcli totemcli totem"#;

fn bash(entries: &[Entry]) -> String {
    let set = |words: &str| format!("words='{words}'");
    fill(BASH, entries)
        .replace("@ALL@", &names(entries.iter(), " "))
        .replace(
            "@OPTIONS@",
            &names(entries.iter().filter(|e| !e.is_mode()), " "),
        )
        .replace("@MODE_WORDS@", &branches(MODES, &" ".repeat(24), set))
        .replace("@VALUES@", &branches(&values(), &" ".repeat(24), set))
}

const ZSH: &str = r#"#compdef totemcli totem
# Zsh completion for TotemCLI, printed by `totemcli --completions zsh`.
_totemcli() {
    local -a modes flags
    local flag
    integer i=2
    modes=(
@MODE_ROWS@
    )
    flags=(
@OPTION_ROWS@
    )
    if (( CURRENT == 2 )); then
        _describe 'mode or option' modes -- flags
        return
    fi
    case $words[2] in
        @MODES@)
            if (( CURRENT == 3 )); then
                case $words[2] in
@MODE_WORDS@
                esac
            elif [[ "$words[2] $words[3]" == '--computer mcp' ]]; then
                (( CURRENT == 4 )) && compadd -- --app
                (( CURRENT > 5 )) && compadd -- --allow-actions --allow-images
            fi
            return
            ;;
    esac
    # Skip values, so `--goal --file` is not read as --file.
    while (( i < CURRENT )); do
        case $words[i] in
            --) return ;;
            @WITH_VALUE@) flag=$words[i]; (( i += 2 )) ;;
            *) (( i += 1 )) ;;
        esac
    done
    if (( i == CURRENT )); then
        _describe 'option' flags
        return
    fi
    case $flag in
        @WITH_PATH@) _files ;;
@VALUES@
    esac
}
# Zsh runs this file as the function when it loads it from fpath.
if [[ $funcstack[1] == _totemcli ]]; then
    _totemcli "$@"
else
    compdef _totemcli totemcli totem
fi"#;

fn zsh(entries: &[Entry]) -> String {
    let add = |words: &str| format!("compadd -- {words}");
    let rows = |mode: bool| {
        entries
            .iter()
            .filter(|e| e.is_mode() == mode)
            .map(|e| format!("        {}", quote(&format!("{}:{}", e.name, e.about))))
            .collect::<Vec<_>>()
            .join("\n")
    };
    fill(ZSH, entries)
        .replace("@MODE_ROWS@", &rows(true))
        .replace("@OPTION_ROWS@", &rows(false))
        .replace("@MODE_WORDS@", &branches(MODES, &" ".repeat(20), add))
        .replace("@VALUES@", &branches(&values(), &" ".repeat(8), add))
}

const FISH: &str = r#"# Fish completion for TotemCLI, printed by `totemcli --completions fish`.
function __totemcli_first
    test (count (commandline -opc)) -eq 1
end
function __totemcli_after
    set -l words (commandline -opc)
    test (count $words) -eq 2; and test "$words[2]" = "$argv[1]"
end
function __totemcli_desktop
    set -l words (commandline -opc)
    test "$words[2] $words[3]" = '--computer mcp'; and test (count $words) $argv
end
function __totemcli_options
    set -l words (commandline -opc)
    not contains -- "$words[2]" @MODES@
end
complete -c totemcli -e
complete -c totem -e
complete -c totem -w totemcli
complete -c totemcli -f
complete -c totemcli -n '__totemcli_desktop -eq 3' -a --app
complete -c totemcli -n '__totemcli_desktop -gt 4' -a '--allow-actions --allow-images'
@RULES@"#;

fn fish(entries: &[Entry]) -> String {
    let mut rules = Vec::new();
    let fixed = values();
    for entry in entries {
        let about = quote_fish(entry.about);
        // Fish lists options only after a dash. Register modes as plain words,
        // so `totemcli ` shows all of them and not just `doctor`.
        if entry.is_mode() {
            let name = entry.name;
            rules.push(format!(
                "complete -c totemcli -n __totemcli_first -a '{name}' -d {about}"
            ));
            continue;
        }
        let mut names = format!("-l {}", entry.name.trim_start_matches('-'));
        if !entry.short.is_empty() {
            names += &format!(" -s {}", entry.short.trim_start_matches('-'));
        }
        let values = fixed.iter().find(|(name, _)| *name == entry.name);
        let value = match values {
            Some((_, words)) => format!(" -x -a '{words}'"),
            None if entry.takes_path() => " -r -F".into(),
            None if entry.takes_value() => " -x".into(),
            None => String::new(),
        };
        rules.push(format!(
            "complete -c totemcli -n __totemcli_options {names}{value} -d {about}"
        ));
    }
    for (name, words) in MODES.iter().filter(|(_, words)| !words.is_empty()) {
        rules.push(format!(
            "complete -c totemcli -n '__totemcli_after {name}' -a '{words}'"
        ));
    }
    FISH.replace(
        "@MODES@",
        &names(entries.iter().filter(|e| e.is_mode()), " "),
    )
    .replace("@RULES@", &rules.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every string literal in `launch` that is exactly one long option or mode.
    fn parsed() -> BTreeSet<&'static str> {
        let source = include_str!("main.rs");
        let start = source.find("fn launch(").unwrap();
        let end = start + source[start..].find("Unknown option").unwrap();
        source[start..end]
            .split('"')
            .filter(|text| {
                *text == "doctor"
                    || text.len() > 2
                        && text.starts_with('-')
                        && text.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
            })
            .collect()
    }

    #[test]
    fn help_lists_every_parsed_option() {
        let mut parsed = parsed();
        assert!(parsed.len() > 30, "launch() moved: {parsed:?}");
        // The private router connector starts this one. Users never type it.
        assert!(parsed.remove("--internal-router"));
        let listed: BTreeSet<_> = entries().iter().map(|e| e.name).collect();
        assert_eq!(
            listed, parsed,
            "Describe each option from launch() in HELP on its own row. Completions read it there."
        );
    }

    #[test]
    fn static_values_belong_to_listed_options() {
        let entries = entries();
        let values = values();
        let rows = || {
            MODES
                .iter()
                .map(|(name, words)| (*name, *words))
                .chain(values.iter().map(|(name, words)| (*name, words.as_str())))
        };
        for (name, _) in rows() {
            assert!(entries.iter().any(|e| e.name == name), "{name}");
        }
        for entry in entries.iter().filter(|e| e.value == "MODE") {
            assert!(
                rows().any(|(name, words)| name == entry.name && !words.is_empty()),
                "{} needs its values listed",
                entry.name
            );
        }
    }

    #[test]
    fn descriptions_stay_inside_their_quotes() {
        let text = r"it's a \ $(touch no) `no`";
        assert_eq!(quote(text), r"'it'\''s a \ $(touch no) `no`'");
        assert_eq!(quote_fish(text), r"'it\'s a \\ $(touch no) `no`'");
    }
}
