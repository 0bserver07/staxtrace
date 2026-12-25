//! What a failed tool call says about the failure.
//!
//! The error of a shell command starts with `Exit code 1`, then comes all that
//! the command printed. What went wrong can be anywhere in there.

/// The exit code of a failed shell command.
#[must_use]
pub fn exit_code(error: &str) -> Option<i64> {
    let (first, _) = error.trim_start().split_once('\n').unwrap_or((error, ""));
    let code = strip_prefix_ci(first.trim(), "exit code ")?;
    code.trim().parse().ok()
}

/// The line that says what went wrong: the first that starts like an error, else
/// the first that sounds like one, else the first there is.
#[must_use]
pub fn reason(error: &str) -> Option<String> {
    let text = without_marks(error);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.chars().any(char::is_alphanumeric))
        .filter(|line| strip_prefix_ci(line, "exit code ").is_none())
        .collect();
    let line = lines
        .iter()
        .find(|line| starts_like_an_error(line))
        .or_else(|| lines.iter().find(|line| sounds_like_an_error(line)))
        .or_else(|| lines.first())?;
    Some((*line).to_string())
}

/// `error: …`, `ValueError: …`, `fatal: …`, `make: error …`.
fn starts_like_an_error(line: &str) -> bool {
    let named = |text: &str| {
        let word: String = text
            .chars()
            .skip_while(|c| !c.is_alphanumeric())
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
            .collect();
        let word = word.trim_end_matches('.').to_lowercase();
        word == "fatal" || word == "panic" || word.ends_with("error") || word.ends_with("exception")
    };
    let after = |(who, text): (&str, &str)| !who.contains(char::is_whitespace) && named(text);
    named(line) || line.split_once(": ").is_some_and(after)
}

fn sounds_like_an_error(line: &str) -> bool {
    const SOUNDS: [&str; 25] = [
        "no such",
        "not found",
        "denied",
        "refused",
        "cannot",
        "can't",
        "could not",
        "couldn't",
        "unable",
        "failed",
        "failure",
        "invalid",
        "unexpected",
        "missing",
        "timed out",
        "timeout",
        "blocked",
        "unknown",
        "unrecognized",
        "must ",
        "not a ",
        "already exists",
        "panicked",
        "aborted",
        "does not exist",
    ];
    let line = line.to_lowercase();
    SOUNDS.iter().any(|sound| line.contains(sound))
}

/// Without the colours of a terminal and Claude Code's `<tool_use_error>`.
fn without_marks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.as_str().starts_with('[') {
            // Up to the letter that says what it does.
            chars.next();
            chars.find(|c| ('\u{40}'..='\u{7e}').contains(c));
        }
    }
    out.replace("<tool_use_error>", "")
        .replace("</tool_use_error>", "")
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exit_code_is_the_first_line() {
        assert_eq!(exit_code("Exit code 101\nerror: x"), Some(101));
        assert_eq!(exit_code("Exit code 1"), Some(1));
        assert_eq!(exit_code("exit code -1\n"), Some(-1));
        assert_eq!(exit_code("make: *** Exit code 1"), None);
        assert_eq!(exit_code("Exit code of the thing"), None);
        assert_eq!(exit_code(""), None);
    }

    #[test]
    fn the_reason_is_found_among_the_rest() {
        for (error, line) in [
            (
                "Exit code 101\n   Compiling shop v0.1.0\nwarning: unused\nerror[E0308]: mismatched types\n --> src/lib.rs:1",
                "error[E0308]: mismatched types",
            ),
            (
                "Exit code 1\nTraceback (most recent call last):\n  File \"a.py\", line 1\nModuleNotFoundError: No module named 'x'",
                "ModuleNotFoundError: No module named 'x'",
            ),
            (
                "Exit code 127\nzsh:1: command not found: shop",
                "zsh:1: command not found: shop",
            ),
            (
                "Exit code 2\ncc -c a.c\nmake: *** [a.o] Error 1\ngcc: fatal error: no input",
                "gcc: fatal error: no input",
            ),
            (
                "Exit code 1\n\u{1b}[31mFAILED\u{1b}[0m tests/a.py",
                "FAILED tests/a.py",
            ),
            (
                "<tool_use_error>File has not been read yet.</tool_use_error>",
                "File has not been read yet.",
            ),
            (
                "Exit code 1\n---\n2 of 3 files differ",
                "2 of 3 files differ",
            ),
        ] {
            assert_eq!(reason(error).as_deref(), Some(line), "{error}");
        }
        assert_eq!(reason("Exit code 1"), None);
        assert_eq!(reason("Exit code 1\n\n---\n"), None);
    }
}
