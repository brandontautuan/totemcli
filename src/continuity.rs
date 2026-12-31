//! Local context budgets and at most one handoff per turn.
use crate::{
    Session, State, native,
    provider::{Agent, Output, clean},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Window {
    Lean,
    #[default]
    Balanced,
    Deep,
}

impl Window {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "lean" => Ok(Self::Lean),
            "balanced" => Ok(Self::Balanced),
            "deep" => Ok(Self::Deep),
            _ => bail!("Choose lean, balanced or deep."),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Lean => "lean",
            Self::Balanced => "balanced",
            Self::Deep => "deep",
        }
    }
    pub fn budget(self) -> (usize, usize) {
        match self {
            Self::Lean => (1, 8_000),
            Self::Balanced => (6, 64_000),
            Self::Deep => (24, 160_000),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub agent: String,
    pub backup: String,
    pub auto_backup: bool,
    pub ask_edits: bool,
    pub window: Window,
    /// Wait for a usage limit's reset and retry the same worker. On by default.
    pub auto_resume: bool,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub native_models: std::collections::BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            agent: String::new(),
            backup: String::new(),
            auto_backup: false,
            ask_edits: false,
            window: Window::default(),
            auto_resume: true,
            native_models: std::collections::BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn preferred(&self, cli: native::Adapter) -> &str {
        self.native_models
            .get(cli.program())
            .map(String::as_str)
            .filter(|model| {
                model
                    .strip_prefix(cli.id())
                    .and_then(|tail| tail.strip_prefix(':'))
                    .is_some_and(native::Adapter::valid_id)
            })
            .unwrap_or(cli.id())
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub turn: u64,
    pub text: String,
}

// Only short, directive user messages are eligible. Never mine a transcript,
// model output, code blocks or attached files for persistent instructions.
fn directive(task: &str) -> bool {
    if task.len() > 512 || task.contains(['\n', '?', '`']) {
        return false;
    }
    let line = format!(" {} ", task.to_ascii_lowercase());
    [
        " always ",
        " never ",
        " must ",
        " do not ",
        " don't ",
        " keep ",
        " preserve ",
        " for all subsequent ",
        " from now on ",
        " going forward ",
        " decision:",
        " convention:",
        " requirement:",
        " we use ",
        " we decided ",
        " our convention ",
        " we agreed ",
        " prefer ",
    ]
    .iter()
    .any(|phrase| line.contains(phrase))
        || line.starts_with(" use ")
}

impl State {
    pub fn remember(&mut self, task: &str, project: bool) {
        self.turn += 1;
        self.latest = task.chars().take(4096).collect();
        let rule = directive(task);
        if self.goal.is_empty() && !(project && rule) {
            self.goal.clone_from(&self.latest);
        } else if rule && self.goal != task && !self.decisions.iter().any(|d| d.text == task) {
            if self.decisions.len() == 16 {
                eprintln!("  Decision list full · /memory to review and replace a rule");
                return;
            }
            self.decisions.push(Decision {
                turn: self.turn,
                text: task.into(),
            });
            if totemcli::styled() {
                eprintln!("  \x1b[2mRemembered · /memory\x1b[0m");
            } else {
                eprintln!(
                    "  Remembered · turn {} · /memory to review · /forget {} to remove",
                    self.turn, self.turn
                );
            }
        }
    }

    pub fn revise(&mut self, action: &str, arg: &str) -> Result<()> {
        let (id, text) = if action == "/decision" {
            ("", arg)
        } else {
            crate::split(arg)
        };
        if action == "/forget" {
            ensure!(text.is_empty(), "Use /forget TURN.");
        } else {
            ensure!(
                !text.is_empty() && text.len() <= 512,
                "Supply a decision of 1 to 512 bytes."
            );
        }
        if action == "/decision" {
            if self.decisions.iter().any(|d| d.text == text) {
                return Ok(());
            }
            ensure!(
                self.decisions.len() < 16,
                "Review /memory and replace a decision first."
            );
            self.turn += 1;
            self.decisions.push(Decision {
                turn: self.turn,
                text: text.to_owned(),
            });
        } else {
            let turn = id
                .parse::<u64>()
                .ok()
                .context("Use a turn number from /memory.")?;
            let index = self
                .decisions
                .iter()
                .position(|d| d.turn == turn)
                .context("No decision at that turn. Check /memory.")?;
            let old = self.decisions.remove(index);
            // Remove the original exchange without touching an independent goal.
            let mut keep = Vec::new();
            for pair in self.history.as_chunks::<2>().0 {
                if pair[0]["content"].as_str() != Some(&old.text) {
                    keep.extend_from_slice(pair);
                }
            }
            self.history = keep;
            if self.latest == old.text {
                self.latest.clear();
            }
            if action == "/replace" {
                self.decisions.insert(
                    index,
                    Decision {
                        turn,
                        text: text.to_owned(),
                    },
                );
            }
        }
        Ok(())
    }
    pub fn history_bytes(&self) -> usize {
        self.history
            .iter()
            .filter_map(|v| v["content"].as_str())
            .map(str::len)
            .sum()
    }
    pub fn trim_history(&mut self, window: Window) {
        Self::trim_pairs(&mut self.history, window);
        if let Some(last) = self.routes.last_mut() {
            Self::trim_pairs(&mut last.history, window);
        }
    }

    pub(crate) fn trim_pairs(history: &mut Vec<Value>, window: Window) {
        let (pairs, bytes) = window.budget();
        let mut total = 0;
        let mut first = history.len();
        for exchange in history.rchunks_exact(2).take(pairs) {
            total += exchange
                .iter()
                .filter_map(|v| v["content"].as_str())
                .map(str::len)
                .sum::<usize>();
            if total > bytes {
                break;
            }
            first -= 2;
        }
        // A long last answer must not evict the question it answers.
        if first == history.len() && first >= 2 {
            first -= 2;
            let pair = &mut history[first..];
            let question = pair[0]["content"].as_str().map_or(0, str::len);
            let answer = pair[1]["content"].as_str().map_or(0, str::len);
            let left = question.min(bytes - answer.min(bytes / 2));
            for (message, limit) in pair.iter_mut().zip([left, bytes - left]) {
                if let Some(text) = message["content"].as_str()
                    && text.len() > limit
                {
                    let half = (limit - " … ".len()) / 2;
                    let head = &text[..text.floor_char_boundary(half)];
                    let tail = &text[text.ceil_char_boundary(text.len() - half)..];
                    message["content"] = format!("{head} … {tail}").into();
                }
            }
        }
        history.drain(..first);
    }
}

#[test]
fn compact_keeps_the_newest_question_and_both_ends_of_a_long_answer() {
    let mut state = State {
        history: vec![
            json!({"content":"previous"}),
            json!({"content":"old"}),
            json!({"content":"What changed?"}),
            json!({"content": format!("start {} end", "界".repeat(9000))}),
        ],
        ..Default::default()
    };
    state.trim_history(Window::Lean);
    assert_eq!(state.history.len(), 2);
    assert_eq!(state.history[0]["content"], "What changed?");
    let reply = state.history[1]["content"].as_str().unwrap();
    assert!(reply.starts_with("start ") && reply.ends_with(" end"));
    assert!(state.history_bytes() <= Window::Lean.budget().1);
}

/// Longest wait before retrying a usage limit; longer resets fall back to normal handling.
pub const MAX_AUTO_RESUME_WAIT: Duration = Duration::from_secs(6 * 60 * 60);
/// Reset times are rounded to the minute, so wait a little longer.
const RESUME_BUFFER: Duration = Duration::from_secs(60);
const MIN_RESUME_WAIT: Duration = Duration::from_secs(60);
/// Short throttles are already retried by the provider; only wait longer ones.
const MIN_THROTTLE_WAIT: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// Usage limit, with the reset time when the error stated one.
    Usage(Option<SystemTime>),
    Context,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Usage(_) => "Worker is rate limited or out of quota. No switch made. Use /backup to check availability.",
            Self::Context => "Context limit reached. Try /compact or attach fewer files.",
        })
    }
}
impl std::error::Error for Limit {}

impl Limit {
    // Only classify a provider error, never a model's normal response.
    pub fn classify(message: &str) -> Option<Self> {
        let text = message.to_ascii_lowercase();
        if [
            "context_length_exceeded",
            "context_window_exceeded",
            "context window exceeded",
            "maximum context length",
            "exceeds the context window",
            "prompt is too long",
            "context limit reached",
        ]
        .iter()
        .any(|v| text.contains(v))
        {
            Some(Self::Context)
        } else if [
            "usage_limit_reached",
            "rate_limit_exceeded",
            "rate_limit_error",
            "insufficient_quota",
            "rate limit reached",
            "rate limit exceeded",
            "usage limit reached",
            "hit your usage limit",
            "you've hit your limit",
            "you’ve hit your limit",
            "reached your usage limit",
            "quota exceeded",
            "out of extra usage",
        ]
        .iter()
        .any(|v| text.contains(v))
        {
            Some(Self::Usage(Self::reset_from(message)))
        } else {
            None
        }
    }

    /// When the error says the limit resets, or None when waiting would not lift it.
    /// Ported from the Pi auto-resume extension (usage-limit.ts).
    pub fn reset_from(message: &str) -> Option<SystemTime> {
        let flat = message.to_ascii_lowercase().replace('_', " ");
        if never_resets(&flat) {
            return None;
        }
        let now = SystemTime::now();
        let reset = parse_reset(message, now)?;
        // A free tier may never come back without a stated time (already None),
        // and a short throttle is retried by the provider itself.
        if !plan_limit(&flat) && throttle(&flat) && reset < now + MIN_THROTTLE_WAIT {
            return None;
        }
        Some(reset)
    }

    /// How long to wait before retrying in place, when auto-resume allows it.
    pub fn resume_wait(&self, auto_resume: bool, now: SystemTime) -> Option<Duration> {
        if !auto_resume {
            return None;
        }
        let Self::Usage(Some(reset)) = self else {
            return None;
        };
        let wait = (*reset + RESUME_BUFFER)
            .duration_since(now)
            .unwrap_or(Duration::ZERO)
            .max(MIN_RESUME_WAIT);
        Some(wait.min(MAX_AUTO_RESUME_WAIT))
    }
}

/// Default on in a terminal. `--no-auto-resume` and scripted runs never wait.
pub fn initial_auto_resume(interactive: bool, flag_off: bool) -> bool {
    interactive && !flag_off
}

/// Wait before retrying a usage limit, respecting Settings, the CLI opt-out and interactivity.
pub fn auto_resume_wait(
    limit: &Limit,
    settings: &Settings,
    interactive: bool,
    now: SystemTime,
) -> Option<Duration> {
    limit.resume_wait(settings.auto_resume && interactive, now)
}

/// `HH:MM UTC` for an announcement line.
pub fn clock(at: SystemTime) -> String {
    let secs = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("{:02}:{:02} UTC", (secs / 3600) % 24, (secs / 60) % 60)
}

// Does `to` appear within `gap` characters after `from`?
fn near(flat: &str, from: &str, to: &str, gap: usize) -> bool {
    flat.match_indices(from).any(|(i, _)| {
        let rest = &flat[i + from.len()..];
        rest.char_indices()
            .take_while(|(n, _)| *n <= gap)
            .any(|(n, _)| rest[n..].starts_with(to))
    })
}

// Limits that waiting does not lift: money, or a cap only an admin can raise.
fn never_resets(flat: &str) -> bool {
    let has = |phrase: &str| flat.contains(phrase);
    has("insufficient credit")
        || has("insufficientcredit")
        || has("insufficient quota")
        || has("insufficient balance")
        || has("insufficientfunds")
        || has("out of budget")
        || has("out of credits")
        || has("workplace individual")
        || has("usage not included")
        || near(flat, "workspace", "usage limit", 20)
}

// Plan limits. These are worth waiting for even when the error gives no time.
fn plan_limit(flat: &str) -> bool {
    flat.contains("gousagelimiterror")
        || near(flat, "usage limit", "reached", 40)
        || near(flat, "usage limit", "exceeded", 40)
        || near(flat, "usage limit", "hit", 40)
        || near(flat, "reached", "usage limit", 60)
        || near(flat, "exceeded", "usage limit", 60)
        || near(flat, "hit", "usage limit", 60)
        || flat.contains("\"code\":1308")
        || flat.contains("\"code\":\"1308\"")
}

// Also used for short throttles, so these need a long enough wait to schedule.
fn throttle(flat: &str) -> bool {
    if flat.contains("rate limit") || flat.contains("ratelimit") || flat.contains("quota") {
        return true;
    }
    if flat.contains("too many requests") || flat.contains("retry delay") {
        return true;
    }
    if flat
        .match_indices("429")
        .any(|(i, _)| bounded(&flat[..i], false) && bounded(&flat[i + 3..], true))
    {
        return true;
    }
    [
        "session limit",
        "weekly limit",
        "daily limit",
        "monthly limit",
        "hourly limit",
    ]
    .iter()
    .any(|v| flat.contains(v))
}

fn bounded(side: &str, at_start: bool) -> bool {
    let ch = if at_start {
        side.chars().next()
    } else {
        side.chars().next_back()
    };
    ch.is_none_or(|c| !c.is_ascii_alphanumeric())
}

/// Reset time stated in error text. Ported from Pi usage-limit.ts: epoch,
/// ISO-8601 with zone, then a relative "in N unit" duration.
pub fn parse_reset(message: &str, now: SystemTime) -> Option<SystemTime> {
    let lower = message.to_ascii_lowercase();
    if let Some(at) = epoch_reset(&lower) {
        return Some(at);
    }
    if let Some(at) = iso_reset(&lower) {
        return Some(at);
    }
    relative_reset(&lower, now)
}

/// Reset time carried as a numeric field in provider JSON (Codex events).
pub fn reset_in_json(value: &Value, at: SystemTime) -> Option<SystemTime> {
    fn walk(value: &Value, at: SystemTime, depth: u8) -> Option<SystemTime> {
        if depth > 4 {
            return None;
        }
        let object = value.as_object()?;
        if let Some(secs) = object
            .get("resets_at")
            .and_then(Value::as_f64)
            .filter(|n| *n > 0.0)
        {
            return Some(UNIX_EPOCH + Duration::from_secs_f64(secs));
        }
        if let Some(secs) = object.get("resets_in_seconds").and_then(Value::as_f64) {
            return Some(at + Duration::from_secs_f64(secs.max(0.0)));
        }
        object.values().find_map(|v| walk(v, at, depth + 1))
    }
    walk(value, at, 0)
}

fn suffixes<'a>(text: &'a str, keys: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    for key in keys {
        let mut start = 0;
        while let Some(pos) = text[start..].find(key) {
            let after = start + pos + key.len();
            out.push(&text[after..]);
            start = after;
        }
    }
    out
}

fn after_key(tail: &str) -> &str {
    let separator = |c: char| c.is_whitespace() || matches!(c, '_' | ':' | '=' | '"');
    let mut rest = tail.trim_start_matches(separator);
    if let Some(next) = rest.strip_prefix("at")
        && next.starts_with(separator)
    {
        rest = next.trim_start_matches(separator);
    }
    rest
}

fn epoch_reset(lower: &str) -> Option<SystemTime> {
    for tail in suffixes(lower, &["resets", "reset", "limit reached|"]) {
        let rest = after_key(tail);
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let seconds = match digits.len() {
            13 => digits.parse::<u64>().ok().map(|ms| ms as f64 / 1000.0),
            10 => digits.parse::<u64>().ok().map(|s| s as f64),
            _ => None,
        };
        if let Some(seconds) = seconds {
            return Some(UNIX_EPOCH + Duration::from_secs_f64(seconds));
        }
    }
    None
}
fn iso_reset(lower: &str) -> Option<SystemTime> {
    for tail in suffixes(lower, &["resets", "reset"]) {
        let rest = after_key(tail);
        if let Some(at) = parse_iso(rest) {
            return Some(at);
        }
    }
    None
}

fn parse_iso(rest: &str) -> Option<SystemTime> {
    let b = rest.as_bytes();
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let num = |from: usize, to: usize| rest.get(from..to)?.parse::<i64>().ok();
    if b.len() < 20
        || !(digit(0) && digit(1) && digit(2) && digit(3) && b[4] == b'-')
        || !(digit(5) && digit(6) && b[7] == b'-' && digit(8) && digit(9))
        || !matches!(b[10], b't' | b' ')
        || !(digit(11) && digit(12) && b[13] == b':' && digit(14) && digit(15))
    {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hour, minute) = (num(11, 13)?, num(14, 16)?);
    let mut at = 16;
    let mut second = 0;
    if b.get(at) == Some(&b':') && digit(at + 1) && digit(at + 2) {
        second = num(at + 1, at + 3)?;
        at += 3;
        if b.get(at) == Some(&b'.') {
            at += 1;
            while digit(at) {
                at += 1;
            }
        }
    }
    // Only with a zone: a bare local time could be in the provider's zone.
    let zone = rest.get(at..)?;
    let offset = if zone == "z" {
        0
    } else {
        let sign = match zone.as_bytes().first()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let body = &zone[1..];
        let digits: Vec<u8> = body
            .bytes()
            .filter(u8::is_ascii_digit)
            .map(|b| b - b'0')
            .collect();
        if digits.len() != 4 || body.chars().any(|c| !c.is_ascii_digit() && c != ':') {
            return None;
        }
        sign * (i64::from(digits[0]) * 600
            + i64::from(digits[1]) * 60
            + i64::from(digits[2]) * 10
            + i64::from(digits[3]))
    };
    let ms = civil_to_epoch_ms(year, month, day, hour, minute, second, offset)?;
    (ms >= 0).then(|| UNIX_EPOCH + Duration::from_millis(ms as u64))
}

fn civil_to_epoch_ms(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    offset_min: i64,
) -> Option<i64> {
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_min * 60;
    Some(secs * 1000)
}

fn relative_reset(lower: &str, now: SystemTime) -> Option<SystemTime> {
    for tail in suffixes(lower, &["again", "retry", "resets", "reset", "requested"]) {
        if let Some(ms) = leading_duration(tail) {
            return Some(now + Duration::from_millis(ms));
        }
    }
    None
}

fn leading_duration(rest: &str) -> Option<u64> {
    let separator = |c: char| c.is_whitespace() || matches!(c, '-' | ':' | '=' | '~' | '"' | '_');
    let mut rest = rest.trim_start_matches(separator);
    for word in ["after", "in"] {
        if let Some(next) = rest.strip_prefix(word)
            && next.starts_with(|c: char| !c.is_ascii_alphabetic())
        {
            rest = next.trim_start_matches(separator);
        }
    }
    duration_ms(rest)
}

fn duration_ms(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut total = 0f64;
    let mut found = false;
    loop {
        if !bytes.get(i).is_some_and(u8::is_ascii_digit) {
            break;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        let value: f64 = match text[start..i].parse() {
            Ok(v) => v,
            Err(_) => break,
        };
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let unit_start = j;
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let unit = text[unit_start..j].to_ascii_lowercase();
        let Some(ms) = unit_ms(&unit) else {
            break;
        };
        total += value * ms as f64;
        found = true;
        i = j;
        while i < bytes.len()
            && (bytes[i].is_ascii_whitespace() || bytes[i] == b',' || bytes[i] == b'+')
        {
            i += 1;
        }
        if bytes[i..].starts_with(b"and")
            && bytes.get(i + 3).is_none_or(|c| !c.is_ascii_alphabetic())
        {
            i += 3;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
    }
    found.then_some(total.round() as u64)
}

fn unit_ms(unit: &str) -> Option<u64> {
    match unit {
        "d" | "day" | "days" => Some(86_400_000),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600_000),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60_000),
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1_000),
        _ => None,
    }
}

// A turn can move once. Subsequent repair attempts use the same worker.
#[derive(Default)]
pub struct Turn {
    enabled: bool,
    next: Option<String>,
    // A self-contained script prompt can be literal text, even when the
    // user's text happens to be valid JSON. Never parse it as a handoff.
    pub literal_task: bool,
    // Reuse the exact message already disclosed to the MCP recipient. Never
    // reconstruct it from the primary's richer input after a switch.
    pub mcp_handoff: Option<Value>,
    fixed: bool,
    pooled_auto: bool,
    pub pooled_context: bool,
}

impl Turn {
    async fn request(
        session: &Session,
        model: &str,
        agent: Option<&Agent>,
        messages: &mut [Value],
        output: Output,
        images: &[crate::images::Image],
    ) -> Result<String> {
        // Compute the estimate at dispatch, including on a retry. Never put a
        // provider's own budget in the transcript or the next worker's prompt.
        let member = model
            .strip_prefix('@')
            .and_then(|id| session.provider.pool.get(id));
        let available = member
            .filter(|m| m.spec.context.is_some() && images.is_empty())
            .and_then(|m| m.free_percent(crate::routing::message_estimate(messages)));
        let original_len = if let Some(worker) = member
            && let Value::String(system) = &mut messages[0]["content"]
        {
            let n = system.len();
            system.push_str(&format!(
                "\nYou are @{} ({}).",
                worker.spec.id, worker.spec.role
            ));
            if let Some(percent) = available {
                system.push_str(&format!(
                    " Estimated context free after this input: ~{percent}%."
                ));
            }
            Some(n)
        } else {
            None
        };
        let request = session.provider.chat(model, messages, output, images);
        let result = if session.interactive
            && totemcli::styled()
            && (!output.silent() || !session.jobs.running())
        {
            let id = agent
                .map(|a| a.id.as_str())
                .or_else(|| model.strip_prefix('@'));
            crate::terminal::reply::run(session, model, id.unwrap_or_default(), request).await
        } else {
            request.await
        };
        if let Some(n) = original_len
            && let Value::String(system) = &mut messages[0]["content"]
        {
            system.truncate(n);
        }
        result
    }

    pub fn new(ordinary: bool, target: &str, agent: Option<&Agent>) -> Self {
        let fixed = agent.is_some_and(|a| !a.model.is_empty());
        let pooled_auto = target == "@auto" && agent.is_some_and(|a| a.model.starts_with('@'));
        Self {
            enabled: pooled_auto || ordinary && !(target == "@auto" && fixed),
            literal_task: false,
            pooled_auto,
            pooled_context: pooled_auto && ordinary,
            fixed,
            next: None,
            mcp_handoff: None,
        }
    }
    pub fn compacted(&self) -> bool {
        self.next.is_some()
    }

    pub fn model<'a>(&'a self, primary: &'a str) -> &'a str {
        self.next.as_deref().unwrap_or(primary)
    }
    pub async fn send(
        &mut self,
        session: &Session,
        primary: &str,
        agent: Option<&Agent>,
        mut messages: Vec<Value>,
        output: Output,
        validate: impl Fn() -> Result<()>,
    ) -> Result<String> {
        // Keep private profile instructions on the selected worker. A backup
        // starts as Solo, including on the second repair attempt.
        if let Some(next) = &self.next {
            session.jobs.switch_handoff(session, next);
        }
        let mut plain = None;
        if let Some(a) = agent
            && self.model(primary) == primary
        {
            let system = &mut messages[0]["content"];
            let original = system.take();
            *system = Value::String(format!(
                "{}\nSpecialty: {}. {}",
                original.as_str().unwrap(),
                a.capabilities.join(", "),
                a.instructions
            ));
            plain = Some(original);
        }
        let first = Self::request(
            session,
            self.model(primary),
            agent.filter(|_| self.model(primary) == primary),
            &mut messages,
            output,
            &session.images,
        )
        .await;
        let error = match first {
            Ok(answer) => return Ok(answer),
            Err(error) => error,
        };
        let Some(&limit) = error.downcast_ref::<Limit>() else {
            return Err(error);
        };
        if !self.enabled || self.next.is_some() || !session.images.is_empty() {
            return Err(error);
        }
        // A usage limit with a stated reset waits in place instead of handing
        // off. Ctrl+C and `/auto-resume off` cancel the wait.
        if let Some(wait) = auto_resume_wait(
            &limit,
            &session.state.settings,
            session.interactive,
            SystemTime::now(),
        ) {
            let resume_at = SystemTime::now() + wait;
            let minutes = wait.as_secs().div_ceil(60);
            eprintln!(
                "  Usage limit · resuming this worker in {minutes}m at {} · Ctrl+C cancels · /auto-resume off to stop",
                clock(resume_at)
            );
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => {
                    return Err(anyhow::anyhow!("Auto-resume cancelled."));
                }
                _ = tokio::time::sleep(wait) => {}
            }
            return Self::request(
                session,
                self.model(primary),
                agent.filter(|_| self.model(primary) == primary),
                &mut messages,
                output,
                &session.images,
            )
            .await;
        }
        let content = messages
            .last()
            .and_then(|v| v["content"].as_str())
            .context("Missing worker request")?;
        let mut data: Value = if self.literal_task {
            json!({"task":content})
        } else {
            serde_json::from_str(content)?
        };
        if let Some(request) = data.as_object_mut() {
            request.remove("your_prior_task");
            if request.remove("review_topics").is_some() {
                request.remove("handoff");
            }
        }
        session
            .state
            .context(&mut data, !self.pooled_auto || self.pooled_context, true);
        let pooled = session.state.settings.auto_backup && primary.starts_with('@');
        let backup = if pooled {
            let task = data["task"].as_str().unwrap_or_default();
            session.pool_backup(primary, task, data.to_string().len(), self.pooled_context)
        } else {
            session.backup_target()
        };
        let destination = if let Some(backup) = backup
            && backup != primary
            && (matches!(limit, Limit::Usage(_)) || pooled || !session.state.settings.auto_backup)
        {
            backup
        } else if limit == Limit::Context && messages.len() > 2 {
            primary
        } else {
            return Err(error);
        };
        validate()?;
        // Preserve the current task, selected files, pending diff and checks.
        // Never forward the conversation transcript or invoke a summarizer.
        if destination != primary {
            if let Some(original) = plain {
                messages[0]["content"] = original;
            }
            if let Some(request) = data.as_object_mut() {
                request.remove("discussion_file");
            }
        }
        let mut compact = [
            messages[0].clone(),
            json!({"role":"user","content":data.to_string()}),
        ];
        let reason = match limit {
            Limit::Usage(_) => "usage limit",
            Limit::Context => "context limit",
        };
        crate::terminal::before_reply();
        session.jobs.switch_handoff(session, destination);
        eprintln!(
            "  {reason} · {} → {} · chat omitted",
            clean(native::Adapter::display(primary)),
            clean(native::Adapter::display(destination))
        );
        let answer = Self::request(
            session,
            destination,
            agent.filter(|_| destination == primary),
            &mut compact,
            output,
            &[],
        )
        .await?;
        if output == Output::WithMcp {
            let [_, user] = compact;
            self.mcp_handoff = Some(user);
        }
        self.next = Some(destination.to_owned());
        Ok(answer)
    }

    pub fn finish(self, session: &mut Session) {
        let state = &mut session.state;
        if let Some(next) = self.next {
            if self.pooled_auto {
                return;
            }
            state.history.clear();
            if next != state.model {
                session.memory = None;
                session.model_source = "backup after a worker limit";
                let previous = std::mem::replace(&mut state.model, next);
                if state.settings.auto_backup {
                    let key = native::Adapter::from_model(&previous)
                        .map_or(previous, |adapter| adapter.id().to_owned());
                    if !state.exhausted.contains(&key) {
                        state.exhausted.push(key);
                    }
                }
                state.settings.backup.clear();
                if self.fixed {
                    state.settings.agent.clear();
                }
                if !totemcli::styled() {
                    eprintln!(
                        "  Using {} for this session · saved default unchanged",
                        native::describe(&state.model)
                    );
                }
            }
        }
    }
}

impl Session {
    pub fn handoff(&mut self, model: String, agent: String) {
        self.state.routes.clear();
        if self.state.model != model {
            self.state.trim_history(Window::Lean);
            self.state.model = model;
            // A compact handoff can use earlier context, but must never
            // persist it to the destination's private notes automatically.
            self.memory = None;
            self.model_source = "chat handoff";
            self.sync_native();
            self.state.settings.backup.clear();
            self.discussion = None;
        }
        self.state.settings.agent = agent;
        self.choices.clear();
    }

    pub fn configure_backup(&mut self, choice: &str) -> Result<()> {
        let model = match choice {
            "auto" | "off" => String::new(),
            _ => self.backup_model(choice)?,
        };
        self.state.settings.backup = model;
        self.state.settings.auto_backup = choice == "auto";
        self.state.exhausted.clear();
        Ok(())
    }

    pub fn backup_target(&self) -> Option<&str> {
        let state = &self.state;
        if !state.settings.auto_backup {
            return (!state.settings.backup.is_empty()).then_some(&state.settings.backup);
        }
        let available = |name: &str| !state.exhausted.iter().any(|previous| previous == name);
        if state.model.starts_with('@') {
            return self
                .provider
                .pool
                .members
                .iter()
                .find(|m| m.agent.model != state.model && m.available())
                .map(|m| m.agent.model.as_str());
        }
        if let Some(active) = native::Adapter::from_model(&state.model) {
            if !matches!(active, native::Adapter::Codex | native::Adapter::Claude) {
                return None;
            }
            return native::Adapter::automatic()
                .find(|other| other.id() != active.id() && available(other.id()))
                .map(|other| state.settings.preferred(other));
        }
        // Keep server workloads on their configured endpoint. Never enumerate
        // the server, guess a model ID, or copy a local server task to a CLI.
        if state.model.is_empty() {
            return None;
        }
        self.profiles
            .iter()
            .map(|p| p.model.as_str())
            .find(|model| {
                !model.is_empty()
                    && *model != state.model
                    && model.len() <= 512
                    && model
                        .chars()
                        .all(|ch| crate::provider::visible(ch) && !ch.is_whitespace())
                    && native::Adapter::from_model(model).is_none()
                    && available(model)
            })
    }

    pub fn backup_label(&self) -> String {
        match (self.state.settings.auto_backup, self.backup_target()) {
            (true, Some(model)) => format!("auto → {}", clean(native::Adapter::display(model))),
            (true, None) => "auto · no available alternative".into(),
            (false, Some(model)) => clean(native::Adapter::display(model)).into_owned(),
            (false, None) => "off".into(),
        }
    }

    pub fn choose_agent(&mut self, value: &str) -> Result<()> {
        let agent = value.trim_start_matches('@');
        ensure!(
            !agent.is_empty(),
            "Use /agent solo, auto or a name from /agents."
        );
        let mut direct = false;
        if !matches!(agent, "auto" | "solo") {
            let profile = self.profile(agent)?;
            direct = self.direct.iter().any(|a| a.id == profile.id);
            let model = profile.model(&self.state.model).to_owned();
            ensure!(!model.is_empty(), "Choose a model first with /model NAME.");
            if model != self.state.model {
                if !self.state.model.is_empty() {
                    println!(
                        "  Agent changed model · cleared earlier chat. Loading this worker's own notes."
                    );
                    self.state.forget();
                }
                self.state.model = model;
                self.model_source = "selected agent";
                if self.interactive {
                    self.load_memory();
                }
                self.state.settings.backup.clear();
            }
        }
        if agent != "auto" {
            self.state.routes.clear();
        }
        self.state.settings.agent = if agent == "solo" || direct {
            String::new()
        } else {
            format!("@{agent}")
        };
        Ok(())
    }

    pub fn backup_model(&self, value: &str) -> Result<String> {
        let model = if let Some(id) = value.strip_prefix('@') {
            self.profile(id)?.model(&self.state.model)
        } else {
            value
        };
        ensure!(
            crate::provider::valid_worker(model),
            "Use a model ID, @profile or off."
        );
        ensure!(
            model != self.state.model,
            "Choose a different backup model."
        );
        Ok(model.to_owned())
    }

    pub fn context_status(&self) {
        let state = &self.state;
        let window = state.settings.window;
        let (pairs, bytes) = window.budget();
        let current = state
            .routes
            .last()
            .map(|a| a.history.as_slice())
            .filter(|v| !v.is_empty())
            .unwrap_or(&state.history);
        println!(
            "  {} · {}/{} turns · {} / {} bytes of chat",
            window.name(),
            current.len() / 2,
            pairs,
            current
                .iter()
                .filter_map(|m| m["content"].as_str())
                .map(str::len)
                .sum::<usize>(),
            bytes
        );
        let mut details = Vec::new();
        if !state.goal.is_empty() {
            details.push("Goal retained".into());
        }
        for (count, label) in [
            (state.decisions.len(), "decision"),
            (
                state.file.iter().count() + state.added.len(),
                "editable file",
            ),
            (state.inputs.len(), "check input"),
            (state.guards.len(), "private guard"),
        ] {
            if count > 0 {
                let suffix = if count == 1 { "" } else { "s" };
                details.push(format!("{count} {label}{suffix}"));
            }
        }
        if !details.is_empty() {
            println!("  {} · /memory", details.join(" · "));
        }
        self.routing_status();
        if state.settings.auto_backup && state.model.starts_with('@') {
            println!("  Auto backup · checks capacity at handoff · no transcript");
        } else if let Some(backup) = self.backup_target() {
            println!(
                "  On a limit → {} · task, goal, decisions and inputs · no transcript",
                clean(backup)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn epoch(secs: i64) -> SystemTime {
        if secs >= 0 {
            UNIX_EPOCH + Duration::from_secs(secs as u64)
        } else {
            UNIX_EPOCH - Duration::from_secs((-secs) as u64)
        }
    }

    fn secs(at: SystemTime) -> i64 {
        match at.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        }
    }

    #[test]
    fn parses_plan_limit_reset_relative_iso_and_epoch() {
        let now = epoch(1_700_000_000);
        // Claude plan limit: "resets 12:06pm (America/New_York)" is a local
        // time with no zone offset, so no reset time can be derived from it.
        assert_eq!(
            parse_reset(
                "You've hit your session limit · resets 12:06pm (America/New_York)",
                now
            ),
            None
        );
        // A plan limit with a stated relative reset.
        let at = parse_reset(
            "You have hit your ChatGPT usage limit. Try again in ~57 min.",
            now,
        )
        .unwrap();
        assert_eq!(secs(at), secs(now) + 57 * 60);
        // "retry after" and compound durations.
        let before = SystemTime::now();
        let at = Limit::reset_from("API Error: Too many requests · retry-after: 1h 30m").unwrap();
        let gap = at.duration_since(before).unwrap().as_secs();
        assert!((5400..=5401).contains(&gap), "got {gap}");
        // Epoch seconds and milliseconds.
        assert_eq!(
            parse_reset("{\"error\":{\"resets_at\":1700003600}}", now),
            Some(epoch(1_700_003_600))
        );
        assert_eq!(
            parse_reset("resets_at: 1700003600000", now),
            Some(epoch(1_700_003_600))
        );
        assert!(parse_reset("resets_at: 1700003600000, try again in 5 min", now).is_some());
        // ISO-8601 with a zone.
        assert_eq!(
            parse_reset("resets_at: 2023-11-14T22:13:20Z", now),
            Some(epoch(1_700_000_000))
        );
        // JSON numeric reset times (Codex events).
        let json = json!({"error": {"details": {"resets_in_seconds": 900}}});
        assert_eq!(
            reset_in_json(&json, now),
            Some(now + Duration::from_secs(900))
        );
        let json = json!({"resets_at": 1700003600});
        assert_eq!(reset_in_json(&json, now), Some(epoch(1_700_003_600)));
    }

    #[test]
    fn throttle_messages_need_a_long_enough_wait() {
        // A long throttle with a stated reset is scheduled.
        assert!(Limit::reset_from("429 Too many requests · try again in 5 minutes").is_some());
        // A short throttle is left to the provider's own retry.
        assert_eq!(
            Limit::reset_from("429 Too many requests · try again in 30 seconds"),
            None
        );
        // Money limits never reset by waiting.
        assert_eq!(
            Limit::reset_from("insufficient_quota · retry in 10 minutes"),
            None
        );
    }

    #[test]
    fn unparseable_errors_keep_the_normal_backup_behaviour() {
        let now = SystemTime::now();
        assert_eq!(Limit::reset_from("rate_limit_exceeded"), None);
        assert_eq!(
            Limit::reset_from("You've hit your limit · resets later"),
            None
        );
        assert_eq!(
            parse_reset("You've hit your limit · resets later", now),
            None
        );
        // No reset time means no schedule.
        assert_eq!(Limit::Usage(None).resume_wait(true, now), None);
    }

    #[test]
    fn opt_out_flag_disables_scheduling_and_waits_are_capped() {
        let now = epoch(1_700_000_000);
        let soon = now + Duration::from_secs(10 * 60);
        let limit = Limit::Usage(Some(soon));
        let on = Settings::default();
        assert!(on.auto_resume, "auto-resume is on by default");
        let wait = auto_resume_wait(&limit, &on, true, now).unwrap();
        // Reset time plus one minute of rounding buffer.
        assert_eq!(wait, Duration::from_secs(11 * 60));
        let off = Settings {
            auto_resume: false,
            ..Settings::default()
        };
        assert_eq!(auto_resume_wait(&limit, &off, true, now), None);
        assert_eq!(limit.resume_wait(false, now), None);
        // Scripted runs never wait.
        assert_eq!(auto_resume_wait(&limit, &on, false, now), None);
        // A far future reset is capped at six hours.
        let far = Limit::Usage(Some(now + Duration::from_secs(48 * 3600)));
        assert_eq!(
            auto_resume_wait(&far, &on, true, now),
            Some(MAX_AUTO_RESUME_WAIT)
        );
        // `--no-auto-resume` (flag_off) disables the interactive default.
        assert!(initial_auto_resume(true, false));
        assert!(!initial_auto_resume(true, true));
        let settings = Settings {
            auto_resume: initial_auto_resume(true, true),
            ..Settings::default()
        };
        assert_eq!(auto_resume_wait(&limit, &settings, true, now), None);
    }

    #[test]
    fn settings_default_on_and_parse_saved_opt_out() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(settings.auto_resume);
        settings.auto_resume = false;
        let saved = serde_json::to_string(&settings).unwrap();
        assert!(saved.contains("\"auto_resume\":false"));
        let loaded: Settings = serde_json::from_str(&saved).unwrap();
        assert!(!loaded.auto_resume);
    }
}
