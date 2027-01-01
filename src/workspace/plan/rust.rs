// Finds `mod name;` declarations. Braces, comments and literals are tokenized so
// that modules declared inside inline modules resolve to the right directory.

pub(super) struct Module {
    pub name: String,
    // Enclosing inline modules, outermost first.
    pub inline: Vec<String>,
    // The outermost inline module has #[path], which starts at the file's folder.
    pub rooted: bool,
    pub path: Option<String>,
    // cfg_attr paths are conditional, so the default location still applies.
    pub alternatives: Vec<String>,
}

#[derive(PartialEq)]
enum Token {
    Word(String),
    Text(String),
    Mark(char),
}

pub(super) fn modules(source: &str) -> Vec<Module> {
    let tokens = tokenize(source);
    let mut found = Vec::new();
    // One entry per open brace. An inline module has its folder and whether
    // #[path] named that folder.
    let mut braces: Vec<Option<(String, bool)>> = Vec::new();
    let (mut path, mut alternatives) = (None, Vec::new());
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Mark('#') if tokens.get(i + 1) == Some(&Token::Mark('[')) => {
                let start = i + 2;
                let mut depth = 1;
                i = start;
                while i < tokens.len() {
                    match tokens[i] {
                        Token::Mark('[') => depth += 1,
                        Token::Mark(']') => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    i += 1;
                }
                let attribute = &tokens[start..i];
                if let Some(value) = path_value(attribute) {
                    path = Some(value);
                } else if matches!(attribute.first(), Some(Token::Word(w)) if w == "cfg_attr") {
                    alternatives
                        .extend((0..attribute.len()).filter_map(|at| path_value(&attribute[at..])));
                }
            }
            Token::Word(word) if word == "mod" => {
                if let Some(Token::Word(name)) = tokens.get(i + 1) {
                    match tokens.get(i + 2) {
                        Some(Token::Mark(';')) => found.push(Module {
                            name: name.clone(),
                            inline: braces.iter().flatten().map(|b| b.0.clone()).collect(),
                            rooted: braces.iter().flatten().next().is_some_and(|b| b.1),
                            path: path.take(),
                            alternatives: std::mem::take(&mut alternatives),
                        }),
                        Some(Token::Mark('{')) => {
                            let explicit = path.take();
                            let named = explicit.is_some();
                            braces.push(Some((explicit.unwrap_or_else(|| name.clone()), named)));
                            alternatives.clear();
                        }
                        _ => {}
                    }
                    i += 2;
                }
            }
            Token::Mark(mark @ ('{' | '}' | ';')) => {
                match mark {
                    '{' => braces.push(None),
                    '}' => {
                        braces.pop();
                    }
                    _ => {}
                }
                path = None;
                alternatives.clear();
            }
            _ => {}
        }
        i += 1;
    }
    found
}

// Matches tokens starting `path = "..."`.
fn path_value(tokens: &[Token]) -> Option<String> {
    match tokens {
        [Token::Word(w), Token::Mark('='), Token::Text(value), ..] if w == "path" => {
            Some(value.clone())
        }
        _ => None,
    }
}

fn tokenize(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut tokens = Vec::new();
    let mut i = 0;
    while let Some(c) = at(i) {
        if c == '/' && at(i + 1) == Some('/') {
            while at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == Some('*') {
            // Block comments nest.
            let mut depth = 0;
            while let Some(c) = at(i) {
                if c == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if c == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c == '"' {
            let mut text = String::new();
            i += 1;
            while let Some(c) = at(i).filter(|&c| c != '"') {
                if c == '\\' {
                    text.extend(at(i + 1));
                    i += 2;
                } else {
                    text.push(c);
                    i += 1;
                }
            }
            tokens.push(Token::Text(text));
            i += 1;
        } else if c == '\'' {
            // A character literal such as '{', as opposed to a lifetime.
            if at(i + 1) == Some('\\') {
                i += 3;
                while at(i).is_some_and(|c| c != '\'') {
                    i += 1;
                }
                i += 1;
            } else if at(i + 2) == Some('\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else if word(c) {
            let start = i;
            while at(i).is_some_and(word) {
                i += 1;
            }
            let name: String = chars[start..i].iter().collect();
            let hashes = (i..).take_while(|&j| at(j) == Some('#')).count();
            if matches!(name.as_str(), "r" | "br" | "cr") && at(i + hashes) == Some('"') {
                let begin = i + hashes + 1;
                let mut end = begin;
                while end < chars.len()
                    && !(chars[end] == '"' && (1..=hashes).all(|n| at(end + n) == Some('#')))
                {
                    end += 1;
                }
                tokens.push(Token::Text(
                    chars[begin..end.min(chars.len())].iter().collect(),
                ));
                i = end + 1 + hashes;
            } else if name == "r" && hashes == 1 && at(i + 1).is_some_and(word) {
                // A raw identifier such as r#type: drop the prefix.
                i += 1;
            } else {
                tokens.push(Token::Word(name));
            }
        } else {
            if !c.is_whitespace() {
                tokens.push(Token::Mark(c));
            }
            i += 1;
        }
    }
    tokens
}
