//! Small static scanner for relative module specifiers. This never loads
//! repository configuration, packages, or a project-supplied resolver.
use std::path::{Component, Path, PathBuf};

pub const EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "ts", "mts", "cts", "jsx", "tsx"];

pub fn supported(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| EXTENSIONS.contains(&ext))
}

fn local(parent: &Path, spec: &str) -> Option<PathBuf> {
    if !spec.starts_with("./") && !spec.starts_with("../")
        || spec.contains(['\\', '?', '#', '%', '\0'])
    {
        return None;
    }
    let mut path = parent.to_path_buf();
    for part in Path::new(spec).components() {
        match part {
            Component::ParentDir if path.pop() => {}
            Component::CurDir => {}
            Component::Normal(s) => path.push(s),
            _ => return None,
        }
    }
    Some(path)
}

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Literal(&'a str),
    Punct(u8),
}

// Consume comments and non-module strings as a unit. Keep byte offsets into
// the original UTF-8 string, including non-ASCII characters in filenames.
fn next<'a>(text: &'a str, i: &mut usize) -> Option<Token<'a>> {
    let bytes = text.as_bytes();
    while let Some(&b) = bytes.get(*i) {
        *i += 1;
        match b {
            b'/' if bytes.get(*i) == Some(&b'/') => {
                *i += memchr::memchr(b'\n', &bytes[*i..]).unwrap_or(bytes.len() - *i);
            }
            b'/' if bytes.get(*i) == Some(&b'*') => {
                *i += 1;
                *i += text[*i..].find("*/")? + 2;
            }
            b'\'' | b'"' | 96 => {
                let start = *i;
                while let Some(&c) = bytes.get(*i) {
                    *i += 1;
                    if c == b {
                        return Some(if b == 96 {
                            Token::Punct(b)
                        } else {
                            Token::Literal(&text[start..*i - 1])
                        });
                    }
                    if c == b'\\' {
                        *i += 1;
                    }
                }
                return None;
            }
            b if b.is_ascii_whitespace() => {}
            b if word(b) => {
                let start = *i - 1;
                while bytes.get(*i).is_some_and(|b| word(*b)) {
                    *i += 1;
                }
                return Some(Token::Word(&text[start..*i]));
            }
            _ => return Some(Token::Punct(b)),
        }
    }
    None
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || !b.is_ascii()
}

pub(super) fn imports(
    text: &str,
    parent: &Path,
    mut known: impl FnMut(&Path) -> bool,
    mut add: impl FnMut(&Path),
) {
    use Token::{Literal, Punct, Word};
    let mut i = 0;
    let mut prev = [None; 3];
    let mut declaration = false;
    while let Some(token) = next(text, &mut i) {
        if let Literal(spec) = token {
            let common = matches!(prev, [p, Some(Word("require")), Some(Punct(b'('))] if p != Some(Punct(b'.')));
            let dynamic = matches!(prev, [p, Some(Word("import")), Some(Punct(b'('))] if p != Some(Punct(b'.')));
            let module = declaration && matches!(prev[2], Some(Word("from" | "import")));
            let mut end = i;
            if (module || (common || dynamic) && next(text, &mut end) == Some(Punct(b')')))
                && let Some(path) = local(parent, spec)
                && let Some(name) = path.to_str()
            {
                if supported(name) && known(&path) {
                    add(&path);
                } else {
                    // Append the extension. Replacing it would turn a dotted
                    // name such as `user.service` into the unrelated `user.ts`.
                    let candidates = |ext: &str| {
                        [
                            PathBuf::from(format!("{name}.{ext}")),
                            path.join(format!("index.{ext}")),
                        ]
                    };
                    if common {
                        if let Some(first) = candidates("js").iter().find(|p| known(p)) {
                            add(first);
                        }
                    } else {
                        // Bundlers differ on resolution order. Pick an omitted
                        // extension only when exactly one local source matches.
                        let mut matches = EXTENSIONS
                            .iter()
                            .flat_map(|ext| candidates(ext))
                            .filter(|p| known(p));
                        if let Some(only) = matches.next()
                            && matches.next().is_none()
                        {
                            add(&only);
                        }
                    }
                }
            }
        }
        match token {
            Word("export" | "import") if prev[2] != Some(Punct(b'.')) => declaration = true,
            Punct(b';' | b'(' | b'=') | Literal(_) => declaration = false,
            _ => {}
        }
        prev.rotate_left(1);
        prev[2] = Some(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_relative_literal_dependencies_inside_the_project() {
        let code = r#"
            import {x,
               y} from '../src/one.ts';
            export * from "./two.mjs";
            import "./setup.mts";
            const m = require( /* local */ './thing');
            const n = import('../other/ñ.cts');
            const a = require("./a.cjs");
            // require('./comment.js')
            /* export * from './comment.mjs' */
            import {ignored} from 'package';
            const str = "import './no.js'";
            require('../../outside.js');
            obj.require('./not-a-module.js');
            require('./dynamic' + suffix);
            require('./bad.js?query');
        "#;
        let mut found = vec![];
        imports(
            code,
            Path::new("test"),
            |_| true,
            |p| {
                found.push(p.display().to_string());
            },
        );
        assert_eq!(
            found,
            [
                "src/one.ts",
                "test/two.mjs",
                "test/setup.mts",
                "test/thing.js",
                "other/ñ.cts",
                "test/a.cjs"
            ]
        );
    }

    #[test]
    fn omitted_extensions_keep_dots_in_the_module_name() {
        let resolve = |code: &str, files: &[&str]| {
            let mut found = vec![];
            imports(
                code,
                Path::new("src"),
                |p| files.iter().any(|f| Path::new(f) == p),
                |p| found.push(p.to_str().unwrap().to_owned()),
            );
            found
        };
        let esm = "import {find} from './user.service';";
        let cjs = "const {find} = require('./user.service');";
        // A shorter sibling must never stand in for the dotted module.
        let siblings = ["src/user.js", "src/user.ts"];
        assert!(resolve(esm, &siblings).is_empty());
        assert!(resolve(cjs, &siblings).is_empty());
        assert_eq!(
            resolve(esm, &["src/user.ts", "src/user.service.ts"]),
            ["src/user.service.ts"]
        );
        assert_eq!(
            resolve(cjs, &["src/user.js", "src/user.service.js"]),
            ["src/user.service.js"]
        );
        assert_eq!(
            resolve(esm, &["src/user.service/index.tsx"]),
            ["src/user.service/index.tsx"]
        );
        assert_eq!(
            resolve(cjs, &["src/user.service/index.js"]),
            ["src/user.service/index.js"]
        );
        let both = ["src/user.service.js", "src/user.service.ts"];
        assert!(resolve(esm, &both).is_empty());
    }
}
