//! Newline-delimited JSON events on stdout for embedding (--events).
//! One compact JSON object per line, flushed immediately. Never multi-line.
use serde_json::{Value, json};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ON.store(true, Ordering::Relaxed);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

// A downstream reader may close early; that must not fail the turn.
pub fn emit(event: &str, fields: Value) {
    if !on() {
        return;
    }
    let mut line = json!({"event": event});
    if let (Some(target), Some(fields)) = (line.as_object_mut(), fields.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

pub fn delta(text: &str) {
    if !text.is_empty() {
        emit("delta", json!({"text": text}));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn events_are_off_until_enabled() {
        assert!(!super::on());
        super::enable();
        assert!(super::on());
    }
}
