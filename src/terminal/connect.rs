//! Keep setup separate from the chat editor, keyboard history and checkpoints.
use super::composer::Picker;
use crate::{
    Session, journal,
    native::Adapter,
    provider::{
        Provider, clean,
        connection::{self, PROVIDERS, Saved, Secret},
    },
};
use anyhow::{Context, Result, bail, ensure};
use rustyline::{Editor, error::ReadlineError, history::MemHistory};
use std::time::Duration;

fn prompt(label: &str) -> Result<String> {
    ensure!(!super::stopping(), "Connection cancelled.");
    let mut editor = Editor::<(), MemHistory>::with_config(rustyline::Config::default())?;
    match editor.readline(&format!("  {label}  › ")) {
        Ok(line) if !super::stopping() => Ok(line.trim().to_owned()),
        Ok(_) | Err(ReadlineError::Eof | ReadlineError::Interrupted) => {
            bail!("Connection cancelled.")
        }
        Err(e) => Err(e.into()),
    }
}

// A separate no-echo input path avoids the line editor's undo, kill ring,
// completion and history. Enable paste framing so multiline pastes cannot
// send the remainder as a chat message. Restore terminal modes on every exit.
#[cfg(unix)]
fn read_key() -> Result<Secret> {
    use nix::poll::{PollFd, PollFlags, poll};
    use nix::sys::termios::{SetArg, Termios, cfmakeraw, tcgetattr, tcsetattr};
    use std::io::{Write, stdin, stdout};
    use std::os::fd::AsFd;

    struct Restore(Termios);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = tcsetattr(stdin(), SetArg::TCSAFLUSH, &self.0);
            let _ = writeln!(stdout(), "\x1b[?2004l");
        }
    }
    let original = tcgetattr(stdin())?;
    let mut raw = original.clone();
    cfmakeraw(&mut raw);
    tcsetattr(stdin(), SetArg::TCSANOW, &raw)?;
    let _restore = Restore(original);
    print!("\x1b[?2004h  API key (hidden)  › ");
    stdout().flush()?;
    let mut key = Secret::new(Vec::with_capacity(4110));
    let mut paste = false;
    let mut invalid = false;
    let mut byte = [0u8; 1];
    // This raw input bypasses readline. Bound the wait so a shutdown can
    // restore echo, discard the partial key and drop the connected tools.
    let input = stdin();
    let mut fds = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
    loop {
        ensure!(!super::stopping(), "Connection cancelled.");
        if poll(&mut fds, 100u16)? == 0 {
            continue;
        }
        ensure!(
            rustix::io::read(&input, &mut byte)? == 1,
            "Connection cancelled."
        );
        match byte[0] {
            3 | 4 => bail!("Connection cancelled."),
            b'\r' | b'\n' if !paste => break,
            8 | 127 if !paste => {
                key.pop();
            }
            21 if !paste => {
                key.clear();
                invalid = false;
            }
            byte => {
                if key.len() >= 4104 {
                    invalid = true;
                    // Continue consuming the paste terminator even when oversized.
                    key.drain(..4096);
                }
                key.push(byte);
                if key.ends_with(b"\x1b[200~") {
                    let length = key.len() - 6;
                    key.truncate(length);
                    paste = true;
                } else if key.ends_with(b"\x1b[201~") {
                    let length = key.len() - 6;
                    key.truncate(length);
                    paste = false;
                }
            }
        }
    }
    ensure!(!super::stopping(), "Connection cancelled.");
    ensure!(!invalid, "API key too long.");
    while key.last().is_some_and(u8::is_ascii_whitespace) {
        key.pop();
    }
    if !key.is_empty() {
        connection::validate(&key)?;
    }
    Ok(key)
}

#[cfg(not(unix))]
fn read_key() -> Result<Secret> {
    bail!("Use TOTEMCLI_BASE_URL and TOTEMCLI_API_KEY on this platform.")
}

pub(super) fn masked_key(key: &[u8]) -> String {
    let text = String::from_utf8_lossy(key);
    let count = text.chars().count();
    if count < 12 {
        return "…".into();
    }
    let first: String = text.chars().take(4).collect();
    let last: String = text.chars().skip(count - 4).collect();
    format!("{first}…{last}")
}

fn distinct(token: &str) -> usize {
    let mut seen = [false; 128];
    let mut count = 0;
    for byte in token.bytes() {
        if byte < 128 && !seen[byte as usize] {
            seen[byte as usize] = true;
            count += 1;
        }
    }
    count
}

fn credential_token(token: &str) -> bool {
    (20..=4096).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_+.=~/".contains(&b))
        && distinct(token) >= 5
}

const KNOWN_PREFIXES: &[&str] = &[
    "sk-",
    "oc_sk_",
    "gsk_",
    "nvap-",
    "ghp_",
    "gho_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "npm_",
    "pypi-",
    "AKIA",
    "ASIA",
    "AIza",
    "hf_",
    "rk_",
    "dop_v1_",
];

fn known_prefix(token: &str) -> bool {
    !is_discussion_token(token) && KNOWN_PREFIXES.iter().any(|p| token.starts_with(p))
}

/// `sk-learn...` is an ordinary word whose casing can vary; compare
/// case-insensitively so `sk-Learn...` is not mistaken for an `sk-` key.
fn is_sk_learn(token: &str) -> bool {
    token
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sk-learn"))
}

/// JWT shapes (header.payload.signature) and `sk-learn...` (an ordinary
/// word that looks like an `sk-` key) are discussion tokens, never keys.
fn is_discussion_token(token: &str) -> bool {
    token.starts_with("eyJ") || token.matches('.').count() >= 2 || is_sk_learn(token)
}

fn char_classes(token: &str) -> usize {
    [
        token.bytes().any(|b| b.is_ascii_lowercase()),
        token.bytes().any(|b| b.is_ascii_uppercase()),
        token.bytes().any(|b| b.is_ascii_digit()),
        token.bytes().any(|b| !b.is_ascii_alphanumeric()),
    ]
    .iter()
    .filter(|present| **present)
    .count()
}

fn bare_credential(token: &str) -> bool {
    // Bare lines trigger only on known provider prefixes. A generic
    // high-entropy blob (JWT, base64, hash) the user pasted to discuss
    // must stay a chat message, not be sent as a Bearer token.
    credential_token(token) && known_prefix(token)
}

fn explicit_credential(token: &str) -> bool {
    if is_discussion_token(token) || !credential_token(token) {
        return false;
    }
    // Without a known prefix, a prose word after "my key is" must look
    // credential-like too, not just long.
    known_prefix(token)
        || (char_classes(token) >= 2 && distinct(token) >= 10)
        || (char_classes(token) >= 3 && distinct(token) >= 5)
}

fn explicit_prefix(prefix: &str) -> bool {
    let prefix = prefix
        .trim_end_matches(['=', ':', ' '])
        .to_ascii_lowercase();
    let mut words: Vec<&str> = prefix.split_whitespace().collect();
    if words.last() == Some(&"=") {
        words.pop();
    }
    let word = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if matches!(words.as_slice(), ["connect", "with"]) {
        return true;
    }
    if matches!(
        words.as_slice(),
        ["use", "this", "key"] | ["use", "this", "api", "key"]
    ) {
        return true;
    }
    let here_rest: Option<&[&str]> = match words.as_slice() {
        ["here's", rest @ ..] | ["heres", rest @ ..] => Some(rest),
        ["here", "is", rest @ ..] => Some(rest),
        _ => None,
    };
    if let Some(rest) = here_rest {
        let key_only = matches!(rest, ["key"] | ["my", "key"])
            || matches!(rest, ["my", middle, "key"] if word(middle));
        if key_only {
            return true;
        }
    }
    if words.first() == Some(&"my") && matches!(words.as_slice(), [.., "key", "is"]) {
        let middle = &words[1..words.len() - 2];
        return middle.len() <= 3 && middle.iter().all(|w| word(w));
    }
    if words.first() == Some(&"set") && matches!(words.as_slice(), [.., "key", "to"]) {
        let middle = &words[1..words.len() - 2];
        return middle.len() <= 2 && middle.iter().all(|w| word(w));
    }
    if words.first() == Some(&"set") && matches!(words.as_slice(), [.., "key"]) {
        let middle = &words[1..words.len() - 1];
        return middle.len() <= 2 && middle.iter().all(|w| word(w));
    }
    false
}

/// Strip framing punctuation around a pasted candidate token.
fn candidate(raw: &str) -> &str {
    raw.trim_matches(['"', '\'', '`'])
        .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}'])
        .trim_matches(['"', '\'', '`'])
}

/// Find a credential anywhere in the line: a lone known-prefix token, or
/// the token right after an anchored phrase (`my api key is ...`,
/// `use this key ...`, `connect with ...`) wherever the phrase sits.
/// Trailing prose after the key does not matter.
pub(super) fn pasted_key(line: &str) -> Option<Secret> {
    if line.len() > 8192 {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    if words.len() == 1 {
        let token = candidate(words[0]);
        return bare_credential(token).then(|| Secret::new(token.as_bytes().to_vec()));
    }
    for index in 1..words.len() {
        let token = candidate(words[index]);
        // The anchored phrase may sit anywhere; check every suffix of
        // the words before the candidate as a possible phrase end.
        let anchored = (0..index).any(|start| explicit_prefix(&words[start..index].join(" ")));
        if anchored && explicit_credential(token) {
            return Some(Secret::new(token.as_bytes().to_vec()));
        }
    }
    None
}

/// Safety net: an anchored phrase anywhere plus a credential-like token
/// after it. Such a line must be erased and never dispatched to chat,
/// even when the token fails the stricter connect bars.
pub(super) fn looks_like_key_line(line: &str) -> bool {
    if line.len() > 8192 {
        return false;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    (1..words.len()).any(|index| {
        (0..index).any(|start| explicit_prefix(&words[start..index].join(" ")))
            && words[index..].iter().any(|raw| {
                let token = candidate(raw);
                token.len() >= 20
                    && !is_sk_learn(token)
                    && token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_+.=~/".contains(&b))
                    && distinct(token) >= 5
            })
    })
}

fn choices() -> Vec<(String, String)> {
    let mut choices = PROVIDERS
        .iter()
        .map(|(id, name, _)| (name.to_string(), id.to_string()))
        .collect::<Vec<_>>();
    choices.push(("Custom OpenAI-compatible server".into(), "custom".into()));
    if let Ok(saved) = Saved::load() {
        for (index, base) in saved.servers.iter().enumerate() {
            choices.push((format!("Saved · {base}"), format!("saved-{}", index + 1)));
        }
    }
    choices
}

pub(super) fn picker() -> Picker {
    let mut picker = Picker::new("Connect an API");
    for (name, id) in choices() {
        picker.add(name, format!("/connect {id}"));
    }
    picker
}

fn server(arg: &str) -> Result<(String, bool)> {
    let options = choices();
    let selection = if arg.is_empty() {
        println!("  Connect an API");
        for (i, (name, _)) in options.iter().enumerate() {
            println!("    {}  {name}", i + 1);
        }
        prompt("Provider")?
    } else {
        arg.to_owned()
    };
    let id = if let Ok(n) = selection.parse::<usize>() {
        &options
            .get(n.wrapping_sub(1))
            .context("Choose a listed provider.")?
            .1
    } else {
        &selection
    };
    if let Some(index) = id
        .strip_prefix("saved-")
        .and_then(|s| s.parse::<usize>().ok())
    {
        let base = Saved::load()?
            .servers
            .get(index.wrapping_sub(1))
            .context("No saved connection at that number.")?
            .clone();
        return Ok((base, true));
    }
    if id.eq_ignore_ascii_case("custom") {
        let base = prompt("API root including /v1")?;
        return Ok((connection::normalize(&base)?, false));
    }
    let (_, _, base) = PROVIDERS
        .iter()
        .find(|(p, _, _)| id.eq_ignore_ascii_case(p))
        .context("Use /connect to choose a provider. Only enter a key at the hidden prompt.")?;
    Ok((base.to_string(), false))
}

fn choose_model(models: &[String]) -> Result<String> {
    let mut filter = String::new();
    loop {
        let list = models
            .iter()
            .filter(|name| name.to_ascii_lowercase().contains(&filter))
            .take(8)
            .collect::<Vec<_>>();
        for (index, name) in list.iter().enumerate() {
            println!("    {}  {name}", index + 1);
        }
        let input = prompt(if models.is_empty() {
            "Model ID"
        } else {
            "Model number, exact ID or /filter"
        })?;
        if let Some(query) = input.strip_prefix('/') {
            filter = query.to_ascii_lowercase();
        } else if let Ok(n) = input.parse::<usize>()
            && !list.is_empty()
        {
            if let Some(model) = list.get(n.wrapping_sub(1)) {
                return Ok(model.to_string());
            }
            println!("  Choose a listed number.");
        } else if input.is_empty() {
            bail!("Connection cancelled.");
        } else {
            ensure!(
                connection::valid_model(&input),
                "Enter a valid server model ID."
            );
            return Ok(input);
        }
    }
}

async fn checked_api(
    base: String,
    saved: bool,
    pool: bool,
    entered: Option<Secret>,
) -> Result<(Provider, String)> {
    println!("  {base}  ·  Ctrl+C to cancel");
    let loopback = pool && crate::provider::pool::local(&base);
    if loopback {
        println!("  Local server · press Enter at the hidden prompt for no key.");
    }
    let key = match entered {
        Some(key) => Some(key),
        None if saved => None,
        None => Some(read_key()?),
    };
    let candidate = if loopback && key.as_ref().is_some_and(|v| v.is_empty()) {
        Provider::local(&base)?
    } else {
        Provider::connect(base, key)?
    };
    println!("  Checking available models…");
    let models = match tokio::time::timeout(Duration::from_secs(12), candidate.discover())
        .await
        .context("Server timed out. Previous connection unchanged.")?
    {
        Ok(list) => list,
        Err(e) if e.is::<connection::NoCatalog>() => vec![],
        Err(e) => return Err(e),
    };
    if models.is_empty() {
        println!("  No catalog available. The first task will test this key and model.");
    }
    let model = choose_model(&models)?;
    ensure!(
        candidate.keyless || !model.contains(candidate.token()?),
        "Enter a model ID, never an API key."
    );
    println!("  Selected {model} · API usage may incur charges.");

    Ok((candidate, model))
}

impl Session {
    fn reset_account(&mut self, model: String) {
        if !self.state.history.is_empty() || !self.state.goal.is_empty() {
            println!("  Account changed · cleared chat, goal and decisions.");
        }
        self.state.forget();
        self.jobs.clear();
        self.state.model = model;
        self.model_source = "/connect";
        self.load_memory();
        self.state.settings.agent.clear();
        self.state.settings.backup.clear();
        self.state.exhausted.clear();
        self.choices.clear();
        self.state.alternatives.clear();
    }

    pub(super) async fn connect(&mut self, arg: &str) -> Result<()> {
        let (service, alias) = crate::split(arg);
        if !alias.is_empty() || service.starts_with('@') {
            let (service, alias) = if service.starts_with('@') {
                (alias, service)
            } else {
                (service, alias)
            };
            return self.add_member(service, alias).await;
        }
        let (base, saved) = server(arg)?;
        ensure!(
            self.journal.is_none() || base == self.provider.base,
            "This checkpoint is bound to its server. Start a fresh session to change endpoints."
        );
        let (candidate, model) = checked_api(base, saved, false, None).await?;
        self.finish_connect(candidate, model, saved).await
    }

    async fn finish_connect(
        &mut self,
        candidate: Provider,
        model: String,
        saved: bool,
    ) -> Result<()> {
        self.finish_connect_redacted(candidate, model, saved, None)
            .await
    }

    async fn finish_connect_redacted(
        &mut self,
        candidate: Provider,
        model: String,
        saved: bool,
        secret: Option<&[u8]>,
    ) -> Result<()> {
        let redact = |text: &str| -> String {
            match secret {
                Some(token) if !token.is_empty() => text.replace(
                    &String::from_utf8_lossy(token).into_owned(),
                    &masked_key(token),
                ),
                _ => text.to_owned(),
            }
        };
        let mut candidate = candidate;
        let mut remember = false;
        if let Some(store) = connection::store_name() {
            let question = if saved {
                "Use as default on startup?".into()
            } else {
                format!("Save in {store} and use on startup?")
            };
            if matches!(
                prompt(&format!("{question} [y/N]"))?
                    .to_ascii_lowercase()
                    .as_str(),
                "yes" | "y"
            ) {
                match candidate.remember_connection() {
                    Ok(()) => remember = true,
                    Err(e) => eprintln!(
                        "  Could not save this connection · {}",
                        clean(&redact(&e.to_string()))
                    ),
                }
            }
        }
        self.provider.adopt(candidate);
        // A fresh untouched session's journal is bound to DEFAULT_BASE by
        // construction; rebind it to the adopted base (no-op when equal).
        // Pool/router/profiles are unchanged by adopt, so scope only moves
        // with the base.
        if let Some(journal) = &mut self.journal {
            journal.rebind(&self.provider, &self.root, &self.profiles)?;
        }
        self.reset_account(model);
        if remember {
            let scope = journal::preference_scope(&self.provider, &self.profiles)?;
            match journal::set_default(&self.provider.base, &scope, Some(&self.state)) {
                Ok(()) => println!("  Saved · shell overrides still take priority."),
                Err(e) => eprintln!(
                    "  Key saved, but could not save the model · {}",
                    clean(&redact(&e.to_string()))
                ),
            }
        } else {
            println!("  Selected for this session only.");
        }
        println!(
            "  Connected · {} · /models to switch · /disconnect to remove",
            self.state.model
        );
        if self.state.file.is_some() {
            println!(
                "  Selected files stay attached. Use /close before your next request to detach."
            );
        }
        Ok(())
    }

    pub(super) async fn connect_pasted(&mut self, key: Secret) -> Result<()> {
        let masked = masked_key(&key);
        let raw = key.clone();
        let secret = key.as_slice().to_vec();
        self.connect_with_key(key, &secret).await.map_err(|error| {
            let mut text = format!("{error:#}");
            let token = String::from_utf8_lossy(&raw);
            if !token.is_empty() {
                text = text.replace(token.as_ref(), &masked);
            }
            anyhow::anyhow!(text)
        })
    }

    async fn connect_with_key(&mut self, key: Secret, secret: &[u8]) -> Result<()> {
        let masked = masked_key(&key);
        println!("  API key {masked} received · nothing sent to chat.");
        // Pool alias selected: rebind that member in place. The main
        // provider, state.model (@alias) and solo account stay untouched.
        if let Some(id) = self.state.model.strip_prefix('@')
            && self
                .provider
                .pool
                .get(id)
                .is_some_and(|m| !m.spec.base.is_empty())
        {
            self.mutable_pool()?;
            let id = id.to_owned();
            let base = self.provider.pool.get(&id).unwrap().spec.base.clone();
            ensure!(
                self.journal.is_none() || base == self.provider.base,
                "This checkpoint is bound to its server. Start a fresh session to change endpoints."
            );
            let (candidate, model) = checked_api(base, false, false, Some(key)).await?;
            let save = if connection::store_name().is_some() {
                matches!(
                    prompt("Save this model and key in the OS credential store? [y/N]")?
                        .to_ascii_lowercase()
                        .as_str(),
                    "yes" | "y"
                )
            } else {
                false
            };
            self.provider
                .pool
                .update_member(&id, candidate, model, save)?;
            println!(
                "  Connected {} · {} · {}",
                self.state.model,
                self.provider.pool.get(&id).unwrap().summary(),
                if save { "saved" } else { "session only" }
            );
            return Ok(());
        }
        let untouched_default = self.provider.base == crate::provider::DEFAULT_BASE
            && !self.provider.connected()
            && crate::provider::config("TOTEMCLI_BASE_URL").is_none();
        let (base, saved) = if self.provider.connected()
            || crate::provider::config("TOTEMCLI_BASE_URL").is_some()
            || (self.journal.is_some() && !untouched_default)
        {
            (self.provider.base.clone(), false)
        } else {
            server("")?
        };
        // Fresh untouched session: the journal was created at open bound to
        // DEFAULT_BASE before any provider existed, so the picker may choose
        // a different base; finish_connect rebinds the journal after adopt.
        ensure!(
            untouched_default || self.journal.is_none() || base == self.provider.base,
            "This checkpoint is bound to its server. Start a fresh session to change endpoints."
        );
        let (candidate, model) = checked_api(base, saved, false, Some(key)).await?;
        self.finish_connect_redacted(candidate, model, saved, Some(secret))
            .await
    }

    pub(super) fn disconnect(&mut self, arg: &str) -> Result<()> {
        if let Some(id) = arg.strip_prefix('@') {
            self.mutable_pool()?;
            self.provider.pool.remove(id)?;
            self.state.remove_route(id);
            if self.state.model == arg {
                let next = self
                    .provider
                    .pool
                    .members
                    .first()
                    .map(|m| m.agent.model.clone())
                    .or_else(|| {
                        Adapter::automatic()
                            .next()
                            .map(|c| self.state.settings.preferred(c).to_owned())
                    })
                    .unwrap_or_default();
                self.reset_account(next);
            }
            if self.state.settings.backup == arg {
                self.state.settings.backup.clear();
            }
            if self.state.team.iter().any(|member| member == id) {
                self.state.team.clear();
                self.state.race = false;
            }
            if self.provider.pool.members.is_empty() && self.state.settings.agent == "@auto" {
                self.state.settings.agent.clear();
            }
            println!("  Disconnected {arg} · other credentials unchanged.");
            return Ok(());
        }
        ensure!(arg.is_empty(), "Use /disconnect or /disconnect @NAME.");
        ensure!(
            self.journal.is_none(),
            "This session is bound to its server. Disconnect outside the checkpoint."
        );
        self.provider.disconnect()?;
        let model = Adapter::automatic()
            .next()
            .map_or("", |cli| self.state.settings.preferred(cli));
        self.reset_account(model.to_owned());
        self.model_source = "API disconnected";
        println!("  Disconnected · use /connect or /model to choose a worker.");
        Ok(())
    }
}

pub(super) fn add_picker() -> Picker {
    let mut picker = Picker::new("Add a model  ·  choose its provider");
    for (name, id) in choices() {
        picker.add(name, format!("/pool add {id}"));
    }
    for cli in Adapter::installed() {
        picker.add(cli.label(), format!("/pool add {}", cli.program()));
    }
    picker
}

impl Session {
    fn mutable_pool(&self) -> Result<()> {
        ensure!(
            self.journal.is_none(),
            "This session is bound to its pool. Change models outside the named checkpoint."
        );
        Ok(())
    }

    async fn add_member(&mut self, service: &str, alias: &str) -> Result<()> {
        use crate::provider::pool::{Spec, valid_id};
        self.mutable_pool()?;
        let id = alias
            .strip_prefix('@')
            .context("Use /connect PROVIDER @NAME. Enter credentials only at the hidden prompt.")?;
        valid_id(id)?;
        ensure!(
            self.provider.pool.get(id).is_none(),
            "Alias already exists. Change it with /pool @NAME or disconnect it first."
        );
        ensure!(
            !self
                .profiles
                .iter()
                .any(|a| a.id == id && !a.model.is_empty()),
            "That alias belongs to your custom agent roster."
        );
        let (client, spec) =
            if let Some(cli) = Adapter::ALL.into_iter().find(|a| a.program() == service) {
                ensure!(
                    cli.executable().is_some(),
                    "Install and sign in to the selected CLI first."
                );
                (
                    Provider::new()?,
                    Spec::new(
                        id,
                        String::new(),
                        self.state.settings.preferred(cli).into(),
                        true,
                    ),
                )
            } else {
                let (base, saved) = server(service)?;
                let (client, model) = checked_api(base.clone(), saved, true, None).await?;
                let spec = Spec::new(id, base, model, client.keyless);
                (client, spec)
            };
        println!(
            "  {alias} · {} · {} · {}",
            spec.provider(),
            spec.model,
            spec.role
        );
        println!("  Auto and pool backups can send tasks and selected files to this worker.");
        let save = if spec.keyless || connection::store_name().is_some() {
            let destination = if spec.keyless {
                "Save this model"
            } else {
                "Save this model and key in the OS credential store"
            };
            matches!(
                prompt(&format!("{destination}? [y/N]"))?
                    .to_ascii_lowercase()
                    .as_str(),
                "y" | "yes"
            )
        } else {
            false
        };
        self.provider.pool.add(spec, client, save)?;
        if self.provider.pool.members.len() == 1 {
            self.state.routes.clear();
        }
        if self.state.model.is_empty() {
            self.state.model = alias.to_owned();
            self.model_source = "connected pool member";
            self.load_memory();
        }
        println!(
            "  Connected {alias} · {} · /agent auto to route · /pool list to inspect",
            if save { "saved" } else { "session only" }
        );
        Ok(())
    }

    pub(super) async fn manage_pool(&mut self, arg: &str) -> Result<()> {
        let (action, options) = crate::split(arg);
        match action {
            "" | "list" => {
                println!(
                    "  Model pool · {} · {}",
                    self.provider.pool.members.len(),
                    if self.provider.router.is_some() {
                        "external routing"
                    } else {
                        "local routing"
                    }
                );
                for m in &self.provider.pool.members {
                    println!("    {}", m.summary());
                }
                println!(
                    "  /pool add    /connect PROVIDER @NAME    /pool save @NAME    /disconnect @NAME"
                );
                println!(
                    "  /agent auto    /route TASK    /pool @fast role=fast cost=10 context=32000 limit=50"
                );
                println!(
                    "  Roles · fast, build, review, local, general · lower cost wins ties · limits count calls this session"
                );
            }
            "save" => {
                let id = options.strip_prefix('@').context("Use /pool save @NAME")?;
                self.provider.pool.save(id)?;
                println!("  Saved @{id} · keys stay in the OS credential store.");
            }
            "add" => {
                self.mutable_pool()?;
                let name = prompt("Alias · fast, builder, review or your own name")?;
                let alias = format!("@{}", name.trim_start_matches('@'));
                self.add_member(options, &alias).await?;
            }
            _ => {
                self.mutable_pool()?;
                let id = action
                    .strip_prefix('@')
                    .context("Use /pool list, /pool add or /pool @NAME.")?;
                self.provider.pool.tune(id, options)?;
                let model_changed = options.split_whitespace().any(|s| s.starts_with("model="));
                if model_changed {
                    self.state.remove_route(id);
                }
                if model_changed && self.state.model == action {
                    self.state.forget();
                    self.jobs.clear();
                    self.load_memory();
                    println!("  Model changed · earlier conversation cleared.");
                }
                println!("  {}", self.provider.pool.get(id).unwrap().summary());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{masked_key, pasted_key};

    fn candidate_expected(line: &str, token: &str) -> String {
        if line.split_whitespace().count() == 1 {
            line.trim_matches('"').to_owned()
        } else {
            token.trim_matches('"').to_owned()
        }
    }

    #[test]
    fn pasted_key_phrases_and_shapes() {
        let token = ["sk-", "AbC123dEf456", "GhI789jK012"].concat();
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV";
        let base64_blob = "dGVzdC1vbmx5LWNvbm5lY3Rpb24tdGVzdC1vbmx5LWNvbm5lY3Rpb24=";
        let true_base64 = "aGVsbG8gd29ybGQtdGhpcyBpcyBhIHRlc3QtdG9rZW4vMTIzNDU2Nzg5MA==";
        let sk_learn = "sk-learn_is_great_for_ml_pipelines_2024";
        for line in [
            format!("my api key is {token}"),
            format!("my key is {token}"),
            format!("set the api key to {token}"),
            format!("set api key = {token}"),
            format!("here's my key: {token}"),
            format!("here is my openai key {token}"),
            format!("use this key: {token}"),
            format!("connect with {token}"),
            format!("my api key is {token},"),
            format!("my api key is {token}."),
            format!("my api key is \"{token}\""),
            format!("use this key {token} please connect it now"),
            format!("please connect with {token} thanks"),
            "sk-abcdefghijklmnopqrstuvwxyz0123456789".into(),
            "oc_sk_abcdefghijklmnopqrstuvwxyz".into(),
            "gsk_abcdefghijklmnopqrstuvwxyz012345".into(),
            "nvap-AbC123dEf456GhI789jK012LmN345".into(),
            "ghp_abcdefghijklmnopqrstuvwxyz012345".into(),
            "xoxb-abcdefghijklmnopqrstuvwxyz01".into(),
            format!("\"{token}\""),
        ] {
            let found = pasted_key(&line).unwrap_or_else(|| panic!("credential paste: {line}"));
            let expected = candidate_expected(&line, &token);
            assert_eq!(
                String::from_utf8_lossy(&found).as_ref(),
                expected.as_str(),
                "{line}"
            );
        }
        assert_eq!(
            String::from_utf8_lossy(
                &pasted_key(&format!(
                    "please use\nmy api key is {}",
                    ["sk-", "AbC123dEf456", "GhI789jK012"].concat()
                ))
                .unwrap_or_else(|| panic!("multiline line 2"))
            )
            .as_ref(),
            ["sk-", "AbC123dEf456", "GhI789jK012"].concat().as_str()
        );
        for line in [
            "what does this key mean in the code?",
            "explain the api key config in this repo",
            "my api key is not working, please help",
            "my api key is notworkingpleasehelpmeplease",
            "sk-short",
            "sk-abc123 rest of a normal sentence",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "connect with sk-short",
            "set the api key to the value from the docs",
            "AbC123dEf456GhI789jK012LmN345OpQ678",
            concat!("api_key=", "[REDACTED]"),
            jwt,
            base64_blob,
            sk_learn,
            &format!("my api key is {jwt}"),
            true_base64,
        ] {
            assert!(pasted_key(line).is_none(), "{line}");
        }
        // Explicit phrase + `sk-learn`-prefixed word: discussion token,
        // never a Bearer, even though it meets the entropy fallback.
        let sk_learn_explicit = format!("sk-{}_is_great_for_ml_pipelines_2024", "learn");
        assert!(pasted_key(&format!("my api key is {sk_learn_explicit}")).is_none());
        assert!(pasted_key(&format!("use this key {sk_learn_explicit} please")).is_none());
        // Case variants are the same ordinary word, not an `sk-` key.
        let sk_learn_cased = format!("sk-{}_is_great_for_ml_pipelines_2024", "Learn");
        assert!(pasted_key(&format!("my api key is {sk_learn_cased}")).is_none());
        assert!(pasted_key(&format!("use this key {sk_learn_cased} please")).is_none());
        let sk_learn_upper = format!("SK-{}_is_great_for_ml_pipelines_2024", "LEARN");
        assert!(pasted_key(&format!("my api key is {sk_learn_upper}")).is_none());
        assert_eq!(masked_key(b"sk-AbC123c123"), "sk-A\u{2026}c123");
        assert_eq!(masked_key(b"12345678"), "\u{2026}");
        assert_eq!(masked_key(b"123456789012"), "1234\u{2026}9012");
    }

    #[test]
    fn key_like_safety_net() {
        use super::looks_like_key_line;
        let token = ["sk-", "AbC123dEf456", "GhI789jK012"].concat();
        assert!(looks_like_key_line(&format!("my api key is {token},")));
        assert!(looks_like_key_line(&format!(
            "use this key {token} please connect it now"
        )));
        assert!(looks_like_key_line(&format!("my api key is {token}.")));
        assert!(looks_like_key_line(
            "my api key is notworkingpleasehelpmeplease"
        ));
        assert!(!looks_like_key_line("what does this key mean in the code?"));
        assert!(!looks_like_key_line(
            "my api key is not working, please help"
        ));
        assert!(!looks_like_key_line("please connect it now"));
        // Same guard in the safety net: the token goes to chat, not erased
        // as a key attempt.
        let sk_learn_explicit = format!("sk-{}_is_great_for_ml_pipelines_2024", "learn");
        assert!(!looks_like_key_line(&format!(
            "my api key is {sk_learn_explicit}"
        )));
        let sk_learn_cased = format!("sk-{}_is_great_for_ml_pipelines_2024", "Learn");
        assert!(!looks_like_key_line(&format!(
            "my api key is {sk_learn_cased}"
        )));
    }
}
