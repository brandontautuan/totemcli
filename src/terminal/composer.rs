//! These guides live in the editor's hint area. They vanish on submit and
//! cannot become part of a completion, draft, history entry or worker request.
use super::{Shortcuts, commands};
use rustyline::{
    Cmd, ConditionalEventHandler, Context, Event, EventContext, RepeatCount,
    highlight::CmdKind,
    hint::{Hint, Hinter},
};
use std::{
    borrow::Cow,
    fmt::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use totemcli::{BAR, DOCK_HINT, DOCK_PROMPT, columns, dimensions, fit, footer};
use unicode_width::UnicodeWidthStr;

// The prompt and foreground worker read the same local switch. The model
// never receives this control and cannot set it through its response.
#[derive(Clone, Default)]
pub(super) struct Permissions(Arc<AtomicUsize>);

impl Permissions {
    pub fn set(&self, ask: bool) {
        if self.ask() != ask {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn ask(&self) -> bool {
        // Preserve the saved preference even in a preview-only process.
        !self.0.load(Ordering::Relaxed).is_multiple_of(2)
    }

    // Even revisions grant Auto. A round trip through Ask revokes the
    // in-flight request even when Auto is on again by the time it finishes.
    pub fn auto_revision(&self) -> Option<usize> {
        let revision = self.0.load(Ordering::Relaxed);
        (!crate::workspace::preview_only() && revision.is_multiple_of(2)).then_some(revision)
    }

    pub fn toggle(&self) {
        if !crate::workspace::preview_only() {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn status(&self, model: &str, width: usize) -> String {
        let locked = crate::workspace::preview_only();
        if model.is_empty() && !locked {
            return String::new();
        }
        let shortcut = if width >= 55 && !locked {
            " ⇧Tab"
        } else {
            ""
        };
        let mode = super::edit_label(self.ask());
        let room = width.saturating_sub(9 + mode.width() + shortcut.width());
        // Prefer the actual recipient and any backup over default values.
        let mut summary = model.to_owned();
        if model.width() > room {
            let mut fields: Vec<_> = model.split("  ·  ").collect();
            for field in ["balanced", "solo"] {
                if summary.width() <= room {
                    break;
                }
                if let Some(pos) = fields.iter().skip(1).position(|s| *s == field) {
                    fields.remove(pos + 1);
                    summary = fields.join("  ·  ");
                }
            }
        }
        format!("{mode}{shortcut}  {summary}")
    }
}

impl ConditionalEventHandler for Permissions {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, _: &EventContext) -> Option<Cmd> {
        self.toggle();
        Some(Cmd::Repaint)
    }
}

// Stay inside readline on the first press. This preserves the cursor, pasted
// images and draft, even when both keys arrive in a single terminal read.
#[derive(Clone, Default)]
pub(super) struct Exit(Arc<Mutex<Option<(Instant, bool)>>>);

impl Exit {
    pub fn arm(&self) {
        *self.0.lock().unwrap() = Some((Instant::now(), true));
    }

    pub fn disarm(&self) {
        *self.0.lock().unwrap() = None;
    }

    fn notice(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        if let Some((_, fresh)) = &mut *state {
            if std::mem::take(fresh) {
                return true;
            }
            // A subsequent edit or navigation redraw cancels confirmation.
            *state = None;
        }
        false
    }
}

impl ConditionalEventHandler for Exit {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, _: &EventContext) -> Option<Cmd> {
        if self
            .0
            .lock()
            .unwrap()
            .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(2))
        {
            return Some(Cmd::Interrupt);
        }
        self.arm();
        Some(Cmd::Repaint)
    }
}

impl rustyline::highlight::Highlighter for Shortcuts {
    // Commit the draft at the transcript cursor on the last editor redraw.
    fn highlight_char(&self, line: &str, _: usize, kind: CmdKind) -> bool {
        if matches!(kind, CmdKind::ForcedRefresh)
            && self.logo.docked()
            && (!line.trim().is_empty() || self.picker.is_some())
            && super::images::dropped(line).is_none()
            && !matches!(crate::split(line.trim()).0, "/image" | "/paste")
        {
            self.logo.finish();
            self.committing.set(true);
        }
        false
    }

    fn highlight<'a>(&self, line: &'a str, _: usize) -> Cow<'a, str> {
        let text = self.draft.highlight(line);
        if self.committing.replace(false)
            && !line.contains(['\n', '\t'])
            && !line.starts_with('/')
            && matches!(text, Cow::Borrowed(_))
        {
            // Wrap only the committed transcript. The editor and provider
            // keep the exact bytes, including spaces and indentation.
            let width = columns().saturating_sub(6).clamp(1, 100);
            if line.width() > width {
                let mut out = String::new();
                let mut used = 0;
                for word in line.split_inclusive(' ') {
                    let n = word.width();
                    if used > 0 && used + n > width {
                        out.push_str("\n    ");
                        used = 0;
                    }
                    out.push_str(word);
                    used += n;
                }
                out.push_str("\x1b[0m");
                return Cow::Owned(out);
            }
        }
        if self.logo.docked() {
            Cow::Owned(format!("{text}\x1b[48;5;236m\x1b[K\x1b[0m"))
        } else {
            Cow::Owned(format!("{text}\x1b[0m"))
        }
    }

    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        default: bool,
    ) -> Cow<'b, str> {
        // Both layouts reserve one row and four columns before the draft.
        if default && prompt.starts_with('\n') {
            let (mut page, docked) = self.logo.prefix();
            if docked {
                page.push_str(DOCK_PROMPT);
            } else {
                page.push_str("\n\x1b[1m  ❯ ");
            }
            Cow::Owned(page)
        } else {
            Cow::Borrowed(prompt)
        }
    }
}

#[derive(Default)]
pub(super) struct Picker {
    title: &'static str,
    pub items: Vec<(String, String)>,
    focus: Arc<AtomicUsize>,
}

struct CancelPicker(Arc<AtomicUsize>);

impl ConditionalEventHandler for CancelPicker {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, _: &EventContext) -> Option<Cmd> {
        self.0.store(usize::MAX, Ordering::Relaxed);
        Some(Cmd::AcceptLine)
    }
}

impl Picker {
    pub fn new(title: &'static str) -> Self {
        Self {
            title,
            ..Self::default()
        }
    }

    pub fn add(&mut self, label: impl Into<String>, action: impl Into<String>) {
        self.items.push((label.into(), action.into()));
    }

    pub fn cancel(&self) -> impl ConditionalEventHandler + 'static {
        CancelPicker(self.focus.clone())
    }

    pub fn cancelled(&self) -> bool {
        self.current() == usize::MAX
    }

    pub fn select(&self, index: usize) {
        self.focus.store(index, Ordering::Relaxed);
    }

    pub fn current(&self) -> usize {
        self.focus.load(Ordering::Relaxed)
    }

    pub fn arrow(&self, down: bool, palette: Palette) -> impl ConditionalEventHandler + 'static {
        Arrow {
            focus: self.focus.clone(),
            count: self.items.len(),
            palette,
            down,
        }
    }

    fn hint(&self, line: &str, width: usize) -> Option<String> {
        let active = if line.is_empty() {
            self.current()
        } else {
            line.parse::<usize>().ok()?.checked_sub(1)?
        };
        self.items.get(active)?;
        let mut text = String::new();
        let rows = dimensions().1;
        let page = if rows == 0 {
            12
        } else {
            rows.saturating_sub(9).clamp(1, 12)
        };
        let count = self.items.len();
        let start = active
            .saturating_sub(page / 2)
            .min(count.saturating_sub(page));
        let digits = count.to_string().len();
        let index = format!("{}/{}", active + 1, count);
        let heading = fit(self.title, width.saturating_sub(8 + index.len()));
        write!(
            text,
            "\n    \x1b[1;36m{heading}\x1b[0m  \x1b[2m{index}\x1b[0m"
        )
        .unwrap();
        for (i, (label, _)) in self.items.iter().enumerate().skip(start).take(page) {
            let key = i + 1;
            let label = fit(label, width.saturating_sub(9 + digits));
            if i == active {
                write!(
                    text,
                    "\n  › \x1b[7m {key:<digits$} \x1b[0m  \x1b[1m{label}\x1b[0m"
                )
                .unwrap();
            } else {
                write!(text, "\n     {key:<digits$}   {label}").unwrap();
            }
        }
        let keys = if width >= 42 {
            "↑↓ move    Enter select    Esc back"
        } else {
            "Enter select   Esc back"
        };
        write!(text, "\n    \x1b[2m{keys}\x1b[0m").unwrap();
        Some(text)
    }
}

struct Arrow {
    focus: Arc<AtomicUsize>,
    count: usize,
    palette: Palette,
    down: bool,
}

impl ConditionalEventHandler for Arrow {
    fn handle(
        &self,
        event: &Event,
        count: RepeatCount,
        positive: bool,
        ctx: &EventContext,
    ) -> Option<Cmd> {
        if !ctx.line().is_empty() {
            return self.palette.handle(event, count, positive, ctx);
        }
        let delta = if self.down { 1 } else { self.count - 1 };
        let next = (self.focus.load(Ordering::Relaxed) + delta) % self.count;
        self.focus.store(next, Ordering::Relaxed);
        Some(Cmd::Repaint)
    }
}

// Slash commands and tab completion share the same source of truth.
#[derive(Clone, Default)]
pub(super) struct Palette(Arc<Mutex<(String, usize)>>);

impl Palette {
    pub fn reset(&self) {
        *self.0.lock().unwrap() = Default::default();
    }
    pub fn choice(&self, line: &str) -> Option<&'static str> {
        let state = self.0.lock().unwrap();
        if state.0 != line {
            return None;
        }
        commands::matches(line).get(state.1).map(|cmd| cmd.name)
    }

    fn render(&self, line: &str, width: usize, rows: usize, out: &mut String, styled: bool) {
        let mut state = self.0.lock().unwrap();
        if state.0 != line {
            state.0 = line.to_owned();
            state.1 = 0;
        }
        let items = commands::matches(line);
        let search = line.starts_with("/?");
        if items.is_empty() {
            if search {
                write!(
                    out,
                    "\n    {}",
                    fit(
                        "No matches · try a shorter keyword",
                        width.saturating_sub(5)
                    )
                )
                .unwrap();
            }
            return;
        }
        let selected = state.1;
        if width < 32 {
            // One row for a narrow split pane. Never shorten a command name.
            let item = items[selected];
            let count = format!("  {}/{}", selected + 1, items.len());
            let remaining = width.saturating_sub(item.name.width() + 5);
            let suffix = if remaining >= count.width() {
                count.as_str()
            } else {
                ""
            };
            write!(out, "\n  › {}{suffix}", item.name).unwrap();
            return;
        }
        let page = if rows == 0 {
            7
        } else {
            rows.saturating_sub(9).clamp(1, 7)
        };
        let start = selected
            .saturating_sub(page / 2)
            .min(items.len().saturating_sub(page));
        let left = if width < 50 { 2 } else { 3 };
        let label_width = if width < 50 { 12 } else { 16 };

        let (accent, dim, reset) = if styled {
            ("\x1b[1;36m", "\x1b[2m", "\x1b[0m")
        } else {
            ("", "", "")
        };
        let title = if search { "Command search" } else { "Commands" };
        let hint = if !search && width >= 46 {
            "    /? search"
        } else {
            ""
        };
        write!(
            out,
            "\n    {accent}{title}{reset}  {dim}{}/{}{hint}{reset}",
            selected + 1,
            items.len()
        )
        .unwrap();
        for (i, cmd) in items.iter().enumerate().skip(start).take(page) {
            let name = if label_width >= 16 {
                cmd.usage
            } else {
                cmd.name
            };
            let space = width.saturating_sub(left + label_width.max(name.width()) + 6);
            let description = fit(cmd.description, space);
            let gap = " ".repeat(left);
            if i == selected && styled {
                write!(
                    out,
                    "\n{gap}›\x1b[7m {name:<label_width$} \x1b[0m  {description}"
                )
                .unwrap();
            } else {
                let mark = if i == selected { "›" } else { " " };
                write!(
                    out,
                    "\n{gap}{mark} {name:<label_width$}   {dim}{description}{reset}"
                )
                .unwrap();
            }
        }
        let keys = match (search, width) {
            (true, 48..) => "↑↓ move   Tab or Enter fill   Esc ×2 clear",
            (true, _) => "↑↓ move   Enter fill",
            (false, 53..) if styled => "↑↓ move   Tab fill   Enter select",
            _ => "↑↓ move   Tab fill",
        };
        write!(out, "\n    {dim}{keys}{reset}").unwrap();
    }
}

impl ConditionalEventHandler for Palette {
    fn handle(&self, event: &Event, _: RepeatCount, _: bool, ctx: &EventContext) -> Option<Cmd> {
        if ctx.pos() != ctx.line().len() || !ctx.line().starts_with('/') {
            return None;
        }
        let count = commands::matches(ctx.line()).len();
        let mut state = self.0.lock().unwrap();
        if state.0 != ctx.line() || count == 0 {
            return None;
        }
        let delta = if event.get(0)?.0 == rustyline::KeyCode::Down {
            1
        } else {
            count - 1
        };
        state.1 = (state.1 + delta) % count;
        Some(Cmd::Repaint)
    }
}

pub(super) struct Guide(String);
impl Hint for Guide {
    fn display(&self) -> &str {
        &self.0
    }
    fn completion(&self) -> Option<&str> {
        None
    }
}

impl Hinter for Shortcuts {
    type Hint = Guide;

    fn hint(&self, line: &str, pos: usize, _: &Context<'_>) -> Option<Guide> {
        let ask = self.permissions.ask();
        let switched = self.last_mode.replace(ask) != ask;
        let notice = if switched {
            Some(
                if ask {
                    "Ask first · review before writing"
                } else {
                    "Auto edits · write workspace changes"
                }
                .into(),
            )
        } else if self.exit.notice() {
            Some("Press Ctrl+C again within 2s to exit".into())
        } else {
            self.draft.notice()
        };
        if !commands::eligible(line) || pos != line.len() {
            self.palette.reset();
        }
        if !self.decorated {
            if notice.is_none() && commands::eligible(line) && pos == line.len() && columns() >= 20
            {
                let mut text = String::new();
                self.palette
                    .render(line, columns(), dimensions().1, &mut text, false);
                return (!text.is_empty()).then_some(Guide(text));
            }
            return notice.map(|message| Guide(format!("\n    {message}")));
        }
        let size = dimensions();
        let width = size.0;
        let status = self.permissions.status(&self.status, width);
        let mut text = String::new();
        if width < 32 {
            self.logo.refresh(size, line, &status, &mut text);
            if width >= 20 && notice.is_none() && commands::eligible(line) && pos == line.len() {
                self.palette.render(line, width, size.1, &mut text, false);
                return (!text.is_empty()).then_some(Guide(text));
            }
            return notice.map(|message| Guide(format!("\n    {message}")));
        }
        let mut action = if line.is_empty() {
            totemcli::shortcuts(width)
        } else if line.starts_with('/') {
            "Enter run"
        } else {
            "Enter send"
        };
        let mut label = String::new();
        if let Some(picker) = &self.picker
            && let Some(menu) = picker.hint(line, width)
        {
            text = menu;
            if line.is_empty() {
                label = fit("Type a number or use ↑↓", width - 5);
            }
            action = "Enter select";
        } else if line.is_empty() {
            label = if let Some(review) = self.review {
                fit(&format!("/diff  Pending · {review}"), width - 5)
            } else if self.follow_up {
                "Ask a follow-up…".into()
            } else {
                totemcli::empty_prompt(width, totemcli::placeholder(&self.status))
            };
            if self.just_selected {
                action = "/default to save";
            }
        } else if line.starts_with("/model ") {
            if matches!(line, "/model codex " | "/model claude ") {
                label = "Enter a model ID".into();
            }
            action = "Enter select";
        } else if self.draft.images_only(line) {
            label = "Ask about this image…".into();
            action = "⌫ remove";
        } else if super::images::dropped(line).is_some() {
            action = "Enter attach";
        } else if line == "?" {
            let capture = if cfg!(target_os = "macos") {
                "Ctrl+S  screenshot      Ctrl+V  paste image"
            } else {
                "Ctrl+V  paste image"
            };
            for row in [
                "@       agents          /       commands",
                "Tab     complete        ↑ ↓     history",
                if crate::workspace::preview_only() {
                    "Preview only    patch writes disabled"
                } else {
                    "Shift+Tab    toggle edit permissions"
                },
                capture,
                "Esc ×2  clear draft     Ctrl+C ×2  exit",
            ] {
                write!(text, "\n    \x1b[2m{}\x1b[0m", fit(row, width - 6)).unwrap();
            }
            action = "Enter full help";
        } else if line.starts_with('@') && pos == line.len() && !line.contains(char::is_whitespace)
        {
            for (id, name) in self
                .agents
                .iter()
                .filter(|(id, _)| id.starts_with(line))
                .take(6)
            {
                let id = fit(id, width - 7);
                let room = width.saturating_sub(8 + id.chars().count().max(12));
                write!(text, "\n    {id:<12}  \x1b[2m{}\x1b[0m", fit(name, room)).unwrap();
            }
            action = if line == "@" {
                "Enter all agents"
            } else {
                "Tab complete"
            };
        } else if commands::eligible(line) && pos == line.len() {
            self.palette.render(line, width, size.1, &mut text, true);
            action = if line.starts_with("/?") {
                "Search only"
            } else {
                "Tab complete"
            };
        }
        if let Some(notice) = notice {
            text = format!("\n    {}", fit(&notice, width - 6));
        }
        let docked = self.logo.refresh(size, line, &status, &mut text);
        if !label.is_empty() {
            let style = if docked { DOCK_HINT } else { "\x1b[2m" };
            text.insert_str(0, &format!("{style}{label}\x1b[0m"));
        }
        // Preview the same recipients as dispatch, with no model discovery
        // on keystrokes. At narrow widths prioritize who will see the input.
        let route = if !line.is_empty() && line.len() <= 512 && self.picker.is_none() {
            self.route_hint(line.trim())
        } else {
            None
        };
        let status = if let Some(hint) = route {
            let room = width.saturating_sub(hint.width() + 12);
            if room < 10 {
                format!("    {}", fit(&hint, width - 6))
            } else {
                footer(width, &fit(&status, room), &hint)
            }
        } else if self.just_selected {
            footer(
                width,
                &fit(&status, width.saturating_sub(12 + action.width())),
                action,
            )
        } else {
            let footer = footer(width, &status, action);
            if action.ends_with("/settings") && !footer.ends_with("/settings") {
                totemcli::footer(width, &status, "/settings")
            } else {
                footer
            }
        };
        if docked {
            write!(
                text,
                "\n{BAR}\x1b[0m\n{}",
                totemcli::highlight_mode(&status)
            )
            .unwrap();
        } else {
            write!(text, "\n{}", totemcli::highlight_mode(&status)).unwrap();
        }
        (!text.is_empty()).then_some(Guide(text))
    }
}

impl Shortcuts {
    fn route_hint(&self, line: &str) -> Option<String> {
        use crate::summon::{self, Intent};
        let known = |id: &str| {
            self.agents
                .iter()
                .any(|(n, _)| n.strip_prefix('@') == Some(id))
        };
        match summon::address(line) {
            Intent::Clarify => Some("Choose an agent · /agents".into()),
            Intent::Direct(address) => {
                let id = address.id;
                Some(if !known(id) {
                    format!("@{id} unavailable")
                } else if address.once {
                    format!("Ask @{id} once")
                } else {
                    format!("Switch to @{id}")
                })
            }
            Intent::Chat if !line.starts_with(['/', '@']) => {
                let group = summon::parse(line).ok()??;
                if group.names.len() < 2 {
                    return None;
                }
                if let Some(id) = group.names.iter().find(|id| !known(id)) {
                    return Some(format!("@{} unavailable", crate::provider::clean(id)));
                }
                Some(format!("Ask @{}", group.names.join(" + @")))
            }
            _ => None,
        }
    }
}
