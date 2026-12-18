//! POSIX shell words: quoting a command line to type it into a shell, and splitting one (for
//! tmux-resurrect's saves, which keep commands as a single string).

/// One argument, quoted for a POSIX shell only when needed.
pub fn quote(arg: &str) -> String {
    let safe = !arg.is_empty()
        && arg.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
        });
    if safe {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// A command line from its arguments.
pub fn join(argv: &[String]) -> String {
    argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

/// Splits a shell command line into words: whitespace, `'…'`, `"…"` (with `\` escapes for `"`,
/// `\`, `$` and `` ` ``), `$'…'` (C escapes) and backslash escapes. No expansions.
pub fn split(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    cur.push(c);
                }
            }
            '"' => {
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&n @ ('"' | '\\' | '$' | '`')) => {
                                cur.push(n);
                                chars.next();
                            }
                            _ => cur.push('\\'),
                        },
                        c => cur.push(c),
                    }
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                in_word = true;
                while let Some(c) = chars.next() {
                    match c {
                        '\'' => break,
                        '\\' => match chars.next() {
                            Some('n') => cur.push('\n'),
                            Some('t') => cur.push('\t'),
                            Some('r') => cur.push('\r'),
                            Some('e' | 'E') => cur.push('\x1b'),
                            Some(n) => cur.push(n),
                            None => {}
                        },
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("nvim"), "nvim");
        assert_eq!(quote("/home/x/notes.md"), "/home/x/notes.md");
        assert_eq!(quote("my box"), "'my box'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        assert_eq!(quote(r#"{"a":1}"#), r#"'{"a":1}'"#);
    }

    #[test]
    fn round_trip() {
        let argv: Vec<String> = ["claude", "--settings", r#"{"x":true}"#, "it's", "", "a b"]
            .iter()
            .map(|&s| s.to_owned())
            .collect();
        assert_eq!(split(&join(&argv)), argv);
    }

    #[test]
    fn splitting() {
        assert_eq!(split(r"rc --name my\ box"), ["rc", "--name", "my box"]);
        assert_eq!(split(r#"a "b \"c\"" $'d\te'"#), ["a", r#"b "c""#, "d\te"]);
        assert_eq!(split("  x  "), ["x"]);
        assert_eq!(split("").len(), 0);
    }
}
