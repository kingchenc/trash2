//! What the program writes: for a terminal, and as JSON.

use std::{fmt::Write, path::Path};

/// What a terminal would act on instead of showing it: control characters, and those that turn
/// the direction of the text, by which a name can pass for another.
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A text with everything unsafe written out, as `\u{1b}`.
pub fn clean(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    for c in text.chars() {
        if is_unsafe(c) {
            clean.extend(c.escape_unicode());
        } else {
            clean.push(c);
        }
    }
    clean
}

/// A path as it is, or in quotes and written out where something in it is unsafe or no text.
pub fn path(path: &Path) -> String {
    match path.to_str() {
        Some(text) if !text.contains(is_unsafe) => text.to_owned(),
        _ => clean(&format!("{path:?}")),
    }
}

/// How long ago something was, both in seconds since the Unix epoch.
pub fn age(then: Option<i64>, now: i64) -> String {
    let Some(then) = then else { return "at some time".to_owned() };
    let seconds = now.saturating_sub(then);
    let (count, unit) = match seconds {
        ..60 => return "just now".to_owned(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        86_400..5_184_000 => (seconds / 86_400, "day"),
        5_184_000..63_072_000 => (seconds / 2_592_000, "month"),
        _ => (seconds / 31_536_000, "year"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

pub fn json_string(text: &str) -> String {
    let mut json = String::with_capacity(text.len() + 2);
    json.push('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => json.extend(['\\', c]),
            // All of them are below U+10000, so one is enough for each.
            c if is_unsafe(c) => write!(json, "\\u{:04x}", u32::from(c)).unwrap(),
            c => json.push(c),
        }
    }
    json.push('"');
    json
}

/// The field `path`. JSON holds text alone, so for a path that is none there is also `raw`: its
/// bytes, on Windows its UTF-16 units.
pub fn json_path(path: &Path) -> String {
    let field = format!("\"path\": {}", json_string(&path.to_string_lossy()));
    if path.to_str().is_some() {
        return field;
    }
    #[cfg(unix)]
    let raw = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(windows)]
    let raw: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).collect();
    format!("{field}, \"raw\": {raw:?}")
}

/// An array with one object a line, each given by its fields.
pub fn json_list(objects: impl Iterator<Item = String>) -> String {
    let lines: Vec<_> = objects.map(|fields| format!("  {{{fields}}}")).collect();
    if lines.is_empty() {
        return "[]\n".to_owned();
    }
    format!("[\n{}\n]\n", lines.join(",\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_a_terminal_acts_on_is_left() {
        for (name, shown) in [
            ("a b.txt", "a b.txt"),
            ("日本語 ü", "日本語 ü"),
            ("red\u{1b}[31m", r#""red\u{1b}[31m""#),
            ("two\nlines", r#""two\nlines""#),
            // U+009B begins a command as well, and the last turns the direction of the text.
            ("\u{9b}31m", r#""\u{9b}31m""#),
            ("exe.\u{202e}gpj", r#""exe.\u{202e}gpj""#),
        ] {
            assert_eq!(path(Path::new(name)), shown);
            assert!(!clean(name).contains(is_unsafe));
        }
        #[cfg(unix)]
        {
            let name = std::os::unix::ffi::OsStrExt::from_bytes(b"\xff\x1b");
            let name: &std::ffi::OsStr = name;
            assert_eq!(path(Path::new(name)), r#""\xFF\u{1b}""#);
            assert_eq!(json_path(Path::new(name)), "\"path\": \"\u{fffd}\\u001b\", \"raw\": [255, 27]");
        }
    }

    #[test]
    fn ages_are_counted_in_one_unit() {
        let now = 1_000_000_000;
        for (seconds, shown) in [
            (-5, "just now"),
            (0, "just now"),
            (59, "just now"),
            (60, "1 minute ago"),
            (3_599, "59 minutes ago"),
            (3_600, "1 hour ago"),
            (86_399, "23 hours ago"),
            (86_400, "1 day ago"),
            (5_183_999, "59 days ago"),
            (5_184_000, "2 months ago"),
            (63_072_000, "2 years ago"),
        ] {
            assert_eq!(age(Some(now - seconds), now), shown);
        }
        assert_eq!(age(None, now), "at some time");
        assert_eq!(age(Some(i64::MIN), i64::MAX), "292471208677 years ago");
    }

    #[test]
    fn json_is_escaped() {
        assert_eq!(json_string("a\"b\\c\n\u{7f}ü"), r#""a\"b\\c\u000a\u007fü""#);
        assert_eq!(
            json_list(["\"a\": 1".to_owned(), "\"a\": 2".to_owned()].into_iter()),
            "[\n  {\"a\": 1},\n  {\"a\": 2}\n]\n"
        );
        assert_eq!(json_list(std::iter::empty()), "[]\n");
    }
}
