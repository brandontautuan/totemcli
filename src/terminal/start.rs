//! Full-screen welcome actions, with or without artwork.
use std::fmt::Write;
use unicode_width::UnicodeWidthStr;

#[derive(Default, Clone, Copy)]
pub(super) enum Start {
    #[default]
    Ready,
    Setup,
    File,
    Review,
}

impl Start {
    fn actions(self) -> [(&'static str, &'static str); 3] {
        let [one, two] = match self {
            Self::Ready => [("/open", "Attach file"), ("/model", "Switch model")],
            Self::File => [
                ("/edit", "Edit selected files"),
                ("/status", "Inspect this session"),
            ],
            Self::Setup => [("/model", "Choose a model"), ("/connect", "Add a provider")],
            Self::Review => [
                ("/diff", "Inspect the changes"),
                ("/status", "Check review status"),
            ],
        };
        [one, two, ("/?", "Search commands")]
    }

    // This row stays outside the animated canvas and clears on typing.
    pub(super) fn row(self, out: &mut String, cols: usize, bottom: usize, dock: usize) {
        if dock < bottom + 4 {
            return;
        }
        let [first, second, search] = self.actions();
        let actions = [first, second, search];
        let count = |items: &[(&str, &str)]| {
            items
                .iter()
                .map(|(cmd, label)| cmd.width() + 2 + label.width())
                .sum::<usize>()
                + (items.len() - 1) * 5
        };
        let pair = [first, search];
        let items = if count(&actions) + 4 <= cols {
            &actions[..]
        } else {
            &pair[..]
        };
        let width = count(items);
        if width + 4 > cols {
            return;
        }
        let y = bottom + (dock - bottom) / 2;
        let x = (cols - width) / 2 + 1;
        write!(out, "\x1b[{y};{x}H").unwrap();
        for (i, (cmd, label)) in items.iter().enumerate() {
            if i > 0 {
                out.push_str("     ");
            }
            write!(out, "\x1b[1;36m{cmd}\x1b[0m  {label}").unwrap();
        }
    }

    // Erase only the shortcut rows on the first keystroke. Clearing the
    // viewport here would also erase pasted input before the editor draws it.
    pub(super) fn erase(
        out: &mut String,
        cols: usize,
        first: usize,
        dock: usize,
        bottom: Option<usize>,
    ) {
        if let Some(bottom) = bottom {
            if dock >= bottom + 4 {
                let y = bottom + (dock - bottom) / 2;
                write!(out, "\x1b[{y};1H\x1b[2K").unwrap();
            }
        } else if let Some((y, height)) = Self::block(cols, first, dock) {
            for row in y..y + height {
                write!(out, "\x1b[{row};1H\x1b[2K").unwrap();
            }
        }
    }

    fn block(cols: usize, first: usize, dock: usize) -> Option<(usize, usize)> {
        let space = dock.saturating_sub(first + 2);
        if cols < 32 || space < 3 {
            return None;
        }
        let height = if space >= 8 && cols >= 36 { 8 } else { 3 };
        Some((first + 1 + (space - height) / 2, height))
    }

    // Both bounds are terminal rows. Leave a blank row around the content.
    pub(super) fn paint(self, out: &mut String, cols: usize, first: usize, dock: usize) {
        let Some((mut y, height)) = Self::block(cols, first, dock) else {
            return;
        };
        if height == 8 {
            let x = (cols - 28) / 2 + 1;
            for line in totemcli::WORD {
                write!(out, "\x1b[{y};{x}H\x1b[1m{line}\x1b[0m").unwrap();
                y += 1;
            }
            y += 2;
        }
        let actions = self.actions();
        let key = actions.iter().map(|(k, _)| k.width()).max().unwrap();
        let label = actions.iter().map(|(_, v)| v.width()).max().unwrap();
        let x = cols.saturating_sub(key + label + 3) / 2 + 1;
        for (cmd, desc) in actions {
            let text = totemcli::fit(desc, cols.saturating_sub(x + key + 3));
            write!(out, "\x1b[{y};{x}H\x1b[1;36m{cmd:<key$}\x1b[0m   {text}").unwrap();
            y += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_fit_between_header_and_composer() {
        for kind in [Start::Setup, Start::Ready, Start::File, Start::Review] {
            for width in 32..100 {
                for first in 4..16 {
                    let mut s = String::new();
                    kind.paint(&mut s, width, first, 19);
                    for row in s.split("\x1b[").filter(|p| p.contains('H')) {
                        let (pos, _) = row.split_once('H').unwrap();
                        let (r, c) = pos.split_once(';').unwrap();
                        let r: usize = r.parse().unwrap();
                        let c: usize = c.parse().unwrap();
                        assert!(r > first && r < 18 && c > 0 && c < width);
                    }
                    assert_eq!(s.contains("/?"), first <= 14);
                }
            }
        }
    }
}
