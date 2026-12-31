//! Terminal colour presets. Every field is a ready-to-print ANSI escape
//! string; `plain` leaves them empty so nothing is emitted.
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub name: &'static str,
    pub accent: &'static str,
    pub dim: &'static str,
    pub bold: &'static str,
    pub reset: &'static str,
    pub ok: &'static str,
    pub warn: &'static str,
    pub err: &'static str,
    pub add: &'static str,
    pub remove: &'static str,
    pub add_ink: &'static str,
    pub remove_ink: &'static str,
    pub comment: &'static str,
    pub string: &'static str,
    pub keyword: &'static str,
    pub kind: &'static str,
    pub number: &'static str,
    pub call: &'static str,
    pub bar: &'static str,
    pub dock_prompt: &'static str,
    pub dock_hint: &'static str,
}

/// Exactly the colours shipped before themes existed.
pub const DEFAULT: Theme = Theme {
    name: "default",
    accent: "\x1b[38;5;78m",
    dim: "\x1b[2m",
    bold: "\x1b[1m",
    reset: "\x1b[0m",
    ok: "\x1b[38;5;114m",
    warn: "\x1b[38;5;183m",
    err: "\x1b[38;5;210m",
    add: "\x1b[48;5;22m\x1b[38;5;120m",
    remove: "\x1b[48;5;52m\x1b[38;5;210m",
    add_ink: "\x1b[38;5;194m",
    remove_ink: "\x1b[38;5;224m",
    comment: "\x1b[38;5;248m",
    string: "\x1b[38;5;186m",
    keyword: "\x1b[38;5;204m",
    kind: "\x1b[38;5;81m",
    number: "\x1b[38;5;183m",
    call: "\x1b[38;5;155m",
    bar: "\x1b[48;5;236m\x1b[2K",
    dock_prompt: "\x1b[48;5;236m\x1b[2K\x1b[0m\n\x1b[48;5;236m\x1b[2K\x1b[38;5;255m  ❯ ",
    dock_hint: "\x1b[48;5;236m\x1b[38;5;250m",
};

/// No colour at all: every escape string is empty.
pub const PLAIN: Theme = Theme {
    name: "plain",
    accent: "",
    dim: "",
    bold: "",
    reset: "",
    ok: "",
    warn: "",
    err: "",
    add: "",
    remove: "",
    add_ink: "",
    remove_ink: "",
    comment: "",
    string: "",
    keyword: "",
    kind: "",
    number: "",
    call: "",
    bar: "",
    dock_prompt: "",
    dock_hint: "",
};

/// Darker colours for white or light backgrounds.
pub const LIGHT: Theme = Theme {
    name: "light",
    accent: "\x1b[38;5;25m",
    dim: "\x1b[2m",
    bold: "\x1b[1m",
    reset: "\x1b[0m",
    ok: "\x1b[38;5;28m",
    warn: "\x1b[38;5;130m",
    err: "\x1b[38;5;124m",
    add: "\x1b[48;5;194m\x1b[38;5;22m",
    remove: "\x1b[48;5;217m\x1b[38;5;88m",
    add_ink: "\x1b[38;5;22m",
    remove_ink: "\x1b[38;5;88m",
    comment: "\x1b[38;5;240m",
    string: "\x1b[38;5;94m",
    keyword: "\x1b[38;5;54m",
    kind: "\x1b[38;5;25m",
    number: "\x1b[38;5;130m",
    call: "\x1b[38;5;90m",
    bar: "\x1b[48;5;253m\x1b[2K",
    dock_prompt: "\x1b[48;5;253m\x1b[2K\x1b[0m\n\x1b[48;5;253m\x1b[2K\x1b[38;5;16m  ❯ ",
    dock_hint: "\x1b[48;5;253m\x1b[38;5;240m",
};

/// Brighter, bolder foregrounds for washed-out displays.
pub const HIGH_CONTRAST: Theme = Theme {
    name: "high-contrast",
    accent: "\x1b[1m\x1b[38;5;39m",
    dim: "\x1b[2m",
    bold: "\x1b[1m",
    reset: "\x1b[0m",
    ok: "\x1b[1m\x1b[38;5;46m",
    warn: "\x1b[1m\x1b[38;5;226m",
    err: "\x1b[1m\x1b[38;5;196m",
    add: "\x1b[48;5;28m\x1b[38;5;231m",
    remove: "\x1b[48;5;88m\x1b[38;5;231m",
    add_ink: "\x1b[38;5;231m",
    remove_ink: "\x1b[38;5;231m",
    comment: "\x1b[38;5;250m",
    string: "\x1b[1m\x1b[38;5;190m",
    keyword: "\x1b[1m\x1b[38;5;213m",
    kind: "\x1b[1m\x1b[38;5;51m",
    number: "\x1b[38;5;226m",
    call: "\x1b[38;5;207m",
    bar: "\x1b[48;5;238m\x1b[2K",
    dock_prompt: "\x1b[48;5;238m\x1b[2K\x1b[0m\n\x1b[48;5;238m\x1b[2K\x1b[1m\x1b[38;5;231m  ❯ ",
    dock_hint: "\x1b[48;5;238m\x1b[38;5;255m",
};

pub const PRESETS: [Theme; 4] = [DEFAULT, PLAIN, LIGHT, HIGH_CONTRAST];

pub fn preset(name: &str) -> Option<Theme> {
    let key = name.trim().to_ascii_lowercase();
    let key = match key.as_str() {
        "default" | "" => "default",
        "plain" | "no-color" | "nocolor" | "none" | "mono" | "off" => "plain",
        "light" => "light",
        "high-contrast" | "highcontrast" | "contrast" => "high-contrast",
        _ => return None,
    };
    PRESETS.iter().copied().find(|t| t.name == key)
}

pub fn names() -> &'static str {
    "default, plain, light, high-contrast"
}

// 0 means "not resolved yet"; 1..=PRESETS.len() index into PRESETS.
static CURRENT: AtomicU8 = AtomicU8::new(0);

fn from_env() -> Option<String> {
    std::env::var("TOTEM_THEME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The active theme. The first call resolves `TOTEM_THEME`; `set` overrides.
pub fn theme() -> Theme {
    let index = CURRENT.load(Ordering::Relaxed);
    if index != 0 {
        return PRESETS[usize::from(index - 1)];
    }
    let chosen = match from_env().as_deref().and_then(preset) {
        Some(t) => t,
        None => DEFAULT,
    };
    let i = (PRESETS.iter().position(|t| t == &chosen).unwrap_or(0) + 1) as u8;
    let _ = CURRENT.compare_exchange(0, i, Ordering::Relaxed, Ordering::Relaxed);
    PRESETS[usize::from(CURRENT.load(Ordering::Relaxed).max(1) - 1)]
}

/// Select a preset by name. Returns a human error for unknown names.
pub fn set(name: &str) -> Result<Theme, String> {
    let Some(chosen) = preset(name) else {
        return Err(format!(
            "Unknown theme '{name}'. Use {}. Nothing changed.",
            names()
        ));
    };
    let i = (PRESETS.iter().position(|t| t == &chosen).unwrap_or(0) + 1) as u8;
    CURRENT.store(i, Ordering::Relaxed);
    Ok(chosen)
}

/// Resolve the startup theme: `TOTEM_THEME` wins over a saved setting.
pub fn apply(saved: &str) {
    let name = from_env()
        .filter(|name| preset(name).is_some())
        .unwrap_or_else(|| saved.to_owned());
    let chosen = preset(&name).unwrap_or(DEFAULT);
    let i = (PRESETS.iter().position(|t| t == &chosen).unwrap_or(0) + 1) as u8;
    CURRENT.store(i, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_matches_shipped_codes_and_plain_emits_nothing() {
        assert_eq!(DEFAULT.accent, "\x1b[38;5;78m");
        assert_eq!(DEFAULT.dim, "\x1b[2m");
        assert_eq!(DEFAULT.bold, "\x1b[1m");
        assert_eq!(DEFAULT.reset, "\x1b[0m");
        assert_eq!(DEFAULT.ok, "\x1b[38;5;114m");
        assert_eq!(DEFAULT.err, "\x1b[38;5;210m");
        assert_eq!(DEFAULT.add, "\x1b[48;5;22m\x1b[38;5;120m");
        assert_eq!(DEFAULT.remove, "\x1b[48;5;52m\x1b[38;5;210m");
        assert_eq!(DEFAULT.add_ink, "\x1b[38;5;194m");
        assert_eq!(DEFAULT.remove_ink, "\x1b[38;5;224m");
        assert_eq!(DEFAULT.comment, "\x1b[38;5;248m");
        assert_eq!(DEFAULT.string, "\x1b[38;5;186m");
        assert_eq!(DEFAULT.keyword, "\x1b[38;5;204m");
        assert_eq!(DEFAULT.kind, "\x1b[38;5;81m");
        assert_eq!(DEFAULT.number, "\x1b[38;5;183m");
        assert_eq!(DEFAULT.call, "\x1b[38;5;155m");
        assert_eq!(DEFAULT.bar, "\x1b[48;5;236m\x1b[2K");
        assert_eq!(
            DEFAULT.dock_prompt,
            "\x1b[48;5;236m\x1b[2K\x1b[0m\n\x1b[48;5;236m\x1b[2K\x1b[38;5;255m  ❯ "
        );
        assert_eq!(DEFAULT.dock_hint, "\x1b[48;5;236m\x1b[38;5;250m");
        // plain: no field contains an escape sequence.
        for field in [
            PLAIN.accent,
            PLAIN.dim,
            PLAIN.bold,
            PLAIN.reset,
            PLAIN.ok,
            PLAIN.warn,
            PLAIN.err,
            PLAIN.add,
            PLAIN.remove,
            PLAIN.add_ink,
            PLAIN.remove_ink,
            PLAIN.comment,
            PLAIN.string,
            PLAIN.keyword,
            PLAIN.kind,
            PLAIN.number,
            PLAIN.call,
            PLAIN.bar,
            PLAIN.dock_prompt,
            PLAIN.dock_hint,
        ] {
            assert!(field.is_empty() && !field.contains('\x1b'));
        }
        // NO_COLOR and non-tty still gate all colour.
        assert!(!crate::color_allowed(true, true, false));
        assert!(!crate::color_allowed(false, false, false));
        assert!(!crate::color_allowed(true, false, true));
        assert!(crate::color_allowed(true, false, false));
        // Unknown names are an error, never a panic.
        assert!(preset("nope").is_none());
        assert!(preset("light").is_some());
        assert!(preset("no-color").is_some());
    }
}
