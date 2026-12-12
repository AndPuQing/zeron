//! Display-only formatting for assistant replies, including saved history.
use std::borrow::Cow;

use pulldown_cmark::{Event, Options, Parser, Tag};

const BROWSER_COMPLETE: &str = "::browser-complete{";

/// Codex emits a standalone completion line after browser work. Keep the title
/// literal, even when it contains Markdown, and leave examples in code alone.
pub fn browser_completions(source: &str) -> Cow<'_, str> {
    if !source.contains(BROWSER_COMPLETE) {
        return Cow::Borrowed(source);
    }
    // As in the transcript parser, malformed Markdown should fall back to
    // the source even if pulldown-cmark fails while finding block boundaries.
    std::panic::catch_unwind(|| render(source)).unwrap_or(Cow::Borrowed(source))
}

fn completion_title(line: &str) -> Option<String> {
    let fields = line.strip_suffix('}')?.trim();
    let value = fields
        .strip_prefix("title")?
        .trim_start()
        .strip_prefix('=')?;
    let title = serde_json::from_str::<String>(value).ok()?;
    if title.trim().is_empty() || title.chars().any(char::is_control) {
        return None;
    }
    Some(title)
}

fn render(source: &str) -> Cow<'_, str> {
    let options = Options::ENABLE_MATH | Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut protected_until = 0;
    let mut copied = 0;
    let mut out = String::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(
                Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Link { .. } | Tag::Image { .. },
            ) => {
                protected_until = protected_until.max(range.end);
                continue;
            }
            Event::Text(_) if range.start >= protected_until.max(copied) => {}
            _ => continue,
        }
        let at = range.start;
        let Some(rest) = source[at..].strip_prefix(BROWSER_COMPLETE) else {
            continue;
        };
        let before = source[..at].rsplit('\n').next().unwrap_or_default();
        if !before.trim().is_empty() {
            continue;
        }
        let line = rest.split('\n').next().unwrap_or_default().trim_end();
        let Some(title) = completion_title(line) else {
            continue;
        };
        out.push_str(&source[copied..at]);
        out.push_str("✓ ");
        for ch in title.trim().chars() {
            if r"\`*_{}[]<>#|~&$!".contains(ch) {
                out.push('\\');
            }
            out.push(ch);
        }
        copied = at + BROWSER_COMPLETE.len() + line.len();
    }
    if copied == 0 {
        return Cow::Borrowed(source);
    }
    out.push_str(&source[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_browser_steps_keep_their_titles_and_surrounding_reply() {
        let step = r#"::browser-complete{title="Prepared Chrome session for relaunch"}"#;
        let reply = format!("Before\n\n{step}\r\n\r\n{step}\n\nAfter");
        assert_eq!(
            browser_completions(&reply),
            "Before\n\n✓ Prepared Chrome session for relaunch\r\n\r\n✓ Prepared Chrome session for relaunch\n\nAfter"
        );
        for end in 0..step.len() {
            assert_eq!(browser_completions(&step[..end]), &step[..end]);
        }
    }

    #[test]
    fn title_is_literal_and_cannot_create_a_link_or_image() {
        let source = r#"::browser-complete{title="检查 \"docs\" } ![photo](a.png) **ok**"}"#;
        let rendered = browser_completions(source);
        let mut plain = String::new();
        for event in Parser::new(&rendered) {
            match event {
                Event::Text(text) => plain.push_str(&text),
                Event::Start(Tag::Paragraph) | Event::End(_) => {}
                other => panic!("unexpected title markup: {other:?}"),
            }
        }
        assert_eq!(plain, r#"✓ 检查 "docs" } ![photo](a.png) **ok**"#);
    }

    #[test]
    fn examples_and_invalid_markers_stay_literal() {
        let step = r#"::browser-complete{title="Done"}"#;
        for text in [
            format!("Example: {step}"),
            format!("{step} trailing words"),
            format!("    {step}"),
            format!("```text\n{step}\n```"),
            format!("`{step}`"),
            format!("[example\n{step}\n](https://example.org)"),
            r#"::browser-complete{title=""}"#.into(),
            r#"::browser-complete{title="Bad\nline"}"#.into(),
            r#"::browser-complete{title="A" title="B"}"#.into(),
        ] {
            assert_eq!(browser_completions(&text), text);
        }
    }
}
