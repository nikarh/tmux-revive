//! An agent's command-line flags: which to keep when its conversation is reopened.

/// How an agent's flags take values, so that a flag's value is never mistaken for the prompt.
#[derive(Debug, Default, Clone, Copy)]
pub struct FlagSpec {
    /// Take one value: `--model opus`.
    pub value: &'static [&'static str],
    /// Take every following word that isn't a flag: `--add-dir a b`.
    pub variadic: &'static [&'static str],
    /// Take the next word unless it is a flag: `--debug api`.
    pub optional: &'static [&'static str],
    /// Pick or start a conversation: the resume command replaces them.
    pub drop: &'static [&'static str],
}

/// The flags worth keeping when a conversation is reopened, with their values. Positional words
/// (an initial prompt, a subcommand) are dropped, and so is everything after `--`.
pub fn keep_flags(spec: &FlagSpec, args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') {
            continue;
        }
        let flag = arg.split_once('=').map_or(arg.as_str(), |(f, _)| f);
        let mut group = vec![arg.clone()];
        if !arg.contains('=') {
            if spec.value.contains(&flag) {
                if let Some(v) = args.get(i) {
                    group.push(v.clone());
                    i += 1;
                }
            } else if spec.variadic.contains(&flag) {
                while let Some(v) = args.get(i).filter(|v| !v.starts_with('-')) {
                    group.push(v.clone());
                    i += 1;
                }
            } else if spec.optional.contains(&flag)
                && let Some(v) = args.get(i).filter(|v| !v.starts_with('-'))
            {
                group.push(v.clone());
                i += 1;
            }
        }
        if !spec.drop.contains(&flag) {
            out.extend(group);
        }
    }
    out
}

/// The first positional word (a subcommand, say), skipping flags and the values of value flags.
pub fn first_word<'a>(spec: &FlagSpec, args: &'a [String]) -> Option<&'a str> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" {
            return args.get(i).map(String::as_str);
        }
        if arg.starts_with('-') {
            if !arg.contains('=') && spec.value.contains(&arg.as_str()) {
                i += 1;
            }
        } else {
            return Some(arg);
        }
    }
    None
}

/// The value given to the first of `flags` (`--flag v` or `--flag=v`).
pub fn flag_value<'a>(flags: &[&str], args: &'a [String]) -> Option<&'a str> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if let Some((f, v)) = arg.split_once('=')
            && f.starts_with("--")
            && flags.contains(&f)
        {
            return Some(v);
        }
        if flags.contains(&arg.as_str()) {
            return it.next().map(String::as_str);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|&a| a.to_owned()).collect()
    }

    const SPEC: FlagSpec = FlagSpec {
        value: &["--model", "-m"],
        variadic: &["--add-dir"],
        optional: &["--debug"],
        drop: &["-c", "--continue", "--resume", "-r"],
    };

    #[test]
    fn keeps_flags_and_values_drops_prompt() {
        let args = s(&[
            "--model",
            "opus",
            "fix the bug",
            "--add-dir",
            "a",
            "b",
            "--debug",
            "-c",
            "--x=1",
        ]);
        assert_eq!(
            keep_flags(&SPEC, &args),
            s(&["--model", "opus", "--add-dir", "a", "b", "--debug", "--x=1"])
        );
    }

    #[test]
    fn drops_resume_with_equals_and_value() {
        assert_eq!(
            keep_flags(&SPEC, &s(&["--resume=abc", "--model=x"])),
            s(&["--model=x"])
        );
        assert_eq!(
            keep_flags(&SPEC, &s(&["--debug", "api", "p"])),
            s(&["--debug", "api"])
        );
        assert_eq!(
            keep_flags(&SPEC, &s(&["--model", "x", "--", "--y"])),
            s(&["--model", "x"])
        );
    }

    #[test]
    fn first_word_skips_values() {
        assert_eq!(first_word(&SPEC, &s(&["--model", "mcp", "rc"])), Some("rc"));
        assert_eq!(first_word(&SPEC, &s(&["--debug", "mcp"])), Some("mcp"));
        assert_eq!(first_word(&SPEC, &s(&["--", "x"])), Some("x"));
        assert_eq!(first_word(&SPEC, &s(&["-c"])), None);
    }

    #[test]
    fn flag_values() {
        assert_eq!(flag_value(&["-C", "--cd"], &s(&["-C", "/w"])), Some("/w"));
        assert_eq!(flag_value(&["-C", "--cd"], &s(&["--cd=/w"])), Some("/w"));
        assert_eq!(flag_value(&["-C", "--cd"], &s(&["x"])), None);
    }
}
