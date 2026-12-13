//! Display-only formatting for assistant replies, including saved history.
use std::{borrow::Cow, collections::BTreeMap};

use pulldown_cmark::{Event, Options, Parser, Tag};

const ANNOTATION: &str = ":codex-annotation{";
const MEMORY: &str = "<oai-mem-citation>";
const PLAN: &str = "<proposed_plan>";
const PLAN_END: &str = "</proposed_plan>";
const VISUALIZE: &str = "visualize";
const WIDGET: &str = "genui";

/// Format known agent markup, never the prompt, stored message or copy buffer.
pub fn display(source: &str) -> Cow<'_, str> {
    if ![ANNOTATION, MEMORY, PLAN, VISUALIZE, WIDGET, "::"]
        .iter()
        .any(|marker| source.contains(marker))
    {
        return Cow::Borrowed(source);
    }
    // As in the transcript parser, malformed Markdown should fall back to
    // the source even if pulldown-cmark fails while finding block boundaries.
    std::panic::catch_unwind(|| render(source)).unwrap_or(Cow::Borrowed(source))
}

// The field values are JSON strings or (for review locations) numbers.
// Consume one at a time: quotes, braces and spaces inside a value are data.
fn fields(mut rest: &str) -> Option<(BTreeMap<&str, String>, &str)> {
    let mut values = BTreeMap::new();
    loop {
        rest = rest.trim_start();
        if let Some(tail) = rest.strip_prefix('}') {
            return Some((values, tail));
        }
        let (name, value) = rest.split_once('=')?;
        let name = name.trim_end();
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_')
            || values.len() >= 12
        {
            return None;
        }
        let value = value.trim_start();
        if !value.starts_with('"')
            && !matches!(name, "index" | "start" | "end" | "priority" | "confidence")
        {
            return None;
        }
        let mut stream = serde_json::Deserializer::from_str(value).into_iter::<serde_json::Value>();
        let decoded = match stream.next()?.ok()? {
            serde_json::Value::String(s) => s,
            serde_json::Value::Number(n) => n.to_string(),
            _ => return None,
        };
        if decoded.trim().is_empty()
            || decoded.chars().any(char::is_control)
            || values.insert(name, decoded).is_some()
        {
            return None;
        }
        rest = &value[stream.byte_offset()..];
        if !rest.starts_with(['}', ' ', '\t']) {
            return None;
        }
    }
}

fn literal(text: &str) -> String {
    let mut out = String::new();
    for ch in text.trim().chars() {
        if r"\`*_{}[]<>#|~&$!".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn standalone(line: &str) -> Option<String> {
    if let Some(json) = line
        .strip_prefix(VISUALIZE)
        .or_else(|| line.strip_prefix(WIDGET))
    {
        let payload: serde_json::Value = serde_json::from_str(json.strip_suffix('')?).ok()?;
        if line.starts_with(VISUALIZE) {
            let path = payload["path"].as_str()?;
            return (!path.trim().is_empty() && !path.chars().any(char::is_control))
                .then(|| format!("Visualization: {}", literal(path)));
        }
        return ["charts_widget_v2", "app_block"]
            .iter()
            .find_map(|key| payload[key].get("content"))
            .map(|_| "Interactive preview unavailable in Zerun.".to_owned());
    }
    let (kind, attrs) = line.strip_prefix("::")?.split_once('{')?;
    let (attrs, "") = fields(attrs)? else {
        return None;
    };
    let get = |name: &str| attrs.get(name).map(String::as_str);
    match kind {
        "browser-complete" if attrs.len() == 1 => Some(format!("✓ {}", literal(get("title")?))),
        "created-thread" if attrs.len() == 1 => {
            if get("threadId").is_some() {
                Some("Thread created".into())
            } else {
                get("clientThreadId").map(|_| "Thread setup queued".into())
            }
        }
        "artifact-template" => Some(format!("Template: {}", literal(get("display_name")?))),
        "codex-inline-vis" => Some(format!("Visualization: {}", literal(get("file")?))),
        "code-comment" => {
            let mut comment = format!("**{}**", literal(get("title")?));
            if let Some(file) = get("file") {
                comment.push_str(" · ");
                comment.push_str(&literal(file));
                if let Some(start) = get("start") {
                    let start = start.parse::<u32>().ok()?;
                    comment.push_str(&format!(":{start}"));
                    if let Some(end) = get("end") {
                        let end = end.parse::<u32>().ok()?;
                        if end > start {
                            comment.push_str(&format!("-{end}"));
                        }
                    }
                }
            }
            Some(format!("{comment}  \n{}", literal(get("body")?)))
        }
        _ => None,
    }
}

// The trailing memory block includes internal rollout IDs, not source links.
fn memory_footer(tail: &str) -> Option<String> {
    let body = tail
        .trim_end()
        .strip_prefix(MEMORY)?
        .strip_suffix("</oai-mem-citation>")?;
    let (entries, ids) = body
        .trim()
        .strip_prefix("<citation_entries>")?
        .split_once("</citation_entries>")?;
    let ids = ids
        .trim()
        .strip_prefix("<rollout_ids>")?
        .strip_suffix("</rollout_ids>")?;
    if !ids
        .chars()
        .all(|c| c.is_ascii_hexdigit() || c == '-' || c.is_whitespace())
    {
        return None;
    }
    let mut notes = Vec::new();
    for entry in entries.trim().lines() {
        let (location, note) = entry.trim().strip_suffix(']')?.split_once("|note=[")?;
        notes.push(format!("Memory: {} · {}", literal(location), literal(note)));
    }
    (!notes.is_empty()).then(|| notes.join("  \n"))
}

fn render(source: &str) -> Cow<'_, str> {
    let options = Options::ENABLE_MATH | Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut protected_until = 0;
    let mut copied = 0;
    let mut out = String::new();
    let mut plan_start = None;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        let at = range.start;
        if at < protected_until.max(copied) {
            continue;
        }
        let tail = &source[at..];
        let starts_line = || {
            source[..at]
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .trim()
                .is_empty()
        };
        if tail.starts_with(MEMORY)
            && matches!(event, Event::Start(Tag::HtmlBlock) | Event::InlineHtml(_))
            && starts_line()
            && let Some(notes) = memory_footer(tail)
        {
            out.push_str(&source[copied..at]);
            out.push_str(&notes);
            copied = source.trim_end().len();
            break;
        }
        match event {
            Event::Start(
                Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Link { .. } | Tag::Image { .. },
            ) => {
                protected_until = protected_until.max(range.end);
                continue;
            }
            Event::Text(_) => {}
            _ => continue,
        }
        if (tail.starts_with("::") || tail.starts_with(['<', ''])) && starts_line() {
            let line = tail.split('\n').next().unwrap_or_default().trim_end();
            if line == PLAN && plan_start.is_none() {
                // Leave the opener visible until its matching line arrives.
                out.push_str(&source[copied..at]);
                plan_start = Some(out.len());
                out.push_str(PLAN);
                copied = at + PLAN.len();
                continue;
            } else if line == PLAN_END
                && let Some(start) = plan_start.take()
            {
                out.replace_range(start..start + PLAN.len(), "");
                out.push_str(&source[copied..at]);
                copied = at + PLAN_END.len();
                continue;
            } else if let Some(display) = standalone(line) {
                out.push_str(&source[copied..at]);
                out.push_str(&display);
                copied = at + line.len();
                continue;
            }
        }
        for (offset, _) in source[range].match_indices(ANNOTATION) {
            let pos = at + offset;
            if pos < copied || source[..pos].ends_with([':', '\\']) {
                continue;
            }
            let rest = &source[pos + ANNOTATION.len()..];
            // Bound each inline lookahead even for repeated malformed openers.
            let line = rest[..rest.floor_char_boundary(1024)]
                .split('\n')
                .next()
                .unwrap_or_default();
            if let Some((attrs, after)) = fields(line)
                && attrs.keys().all(|k| matches!(*k, "index" | "id"))
                && let Some(index) = attrs.get("index").and_then(|v| v.parse::<u32>().ok())
            {
                out.push_str(&source[copied..pos]);
                out.push_str(&format!("〔{index}〕"));
                copied = pos + ANNOTATION.len() + line.len() - after.len();
            }
        }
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
    fn annotations_are_inline_and_do_not_expose_internal_ids() {
        let mark = r#":codex-annotation{index="1" id="opaque"}"#;
        let reply = format!("中文 {mark} next{mark}.");
        assert_eq!(display(&reply), "中文 〔1〕 next〔1〕.");
        for example in [
            format!("`{mark}`"),
            format!("[{mark}](url)"),
            format!("\\{mark}"),
            format!("~~~\n{mark}\n~~~"),
            format!("$x{mark}$"),
            format!(":{mark}"),
        ] {
            assert_eq!(display(&example), example);
        }
    }

    #[test]
    fn plan_body_keeps_markdown_and_memory_shows_sources_without_internal_ids() {
        let plan = "<proposed_plan>\n# Title\n\n- [ ] First\n</proposed_plan>";
        assert_eq!(display(plan).trim(), "# Title\n\n- [ ] First");
        let annotated = "<proposed_plan>\nStep :codex-annotation{index=\"2\"}\n</proposed_plan>";
        assert_eq!(display(annotated).trim(), "Step 〔2〕");
        let footer = "<oai-mem-citation>\n<citation_entries>\nMEMORY.md:1-3|note=[context]\n</citation_entries>\n<rollout_ids>\n1234-abcd\n</rollout_ids>\n</oai-mem-citation>";
        for prefix in ["", "Result\n", "Result\n\n"] {
            assert_eq!(
                display(&format!("{prefix}{footer}")),
                format!("{prefix}Memory: MEMORY.md:1-3 · context")
            );
        }
        for raw in [footer, plan] {
            for end in 0..raw.len() {
                assert_eq!(display(&raw[..end]), &raw[..end]);
            }
            let code = format!("~~~\n{raw}\n~~~");
            assert_eq!(display(&code), code);
        }
    }

    #[test]
    fn standalone_directives_are_inert() {
        let review = r#"::code-comment{title="[P1] Fix" body="Handle } here" file="src/a.rs" start=2 end=4 priority=1 confidence=0.9}"#;
        assert_eq!(
            display(review),
            "**\\[P1\\] Fix** · src/a.rs:2-4  \nHandle \\} here"
        );
        for (raw, expected) in [
            (r#"::created-thread{threadId="abc"}"#, "Thread created"),
            (
                r#"::created-thread{clientThreadId="abc"}"#,
                "Thread setup queued",
            ),
            (
                r#"::artifact-template{display_name="Notes" skill_name="notes"}"#,
                "Template: Notes",
            ),
            (
                r#"::codex-inline-vis{file="plot.html"}"#,
                "Visualization: plot.html",
            ),
            (
                r#"visualize{"path":"/plot.html","mode":"wide"}"#,
                "Visualization: /plot.html",
            ),
            (
                r#"genui{"app_block":{"content":"<section>...</section>"}}"#,
                "Interactive preview unavailable in Zerun.",
            ),
        ] {
            assert_eq!(display(raw), expected);
            let example = format!("Example: {raw}");
            assert_eq!(display(&example), example);
        }
    }

    #[test]
    fn completed_browser_steps_keep_their_titles_and_surrounding_reply() {
        let step = r#"::browser-complete{title="Prepared Chrome session for relaunch"}"#;
        let reply = format!("Before\n\n{step}\r\n\r\n{step}\n\nAfter");
        assert_eq!(
            display(&reply),
            "Before\n\n✓ Prepared Chrome session for relaunch\r\n\r\n✓ Prepared Chrome session for relaunch\n\nAfter"
        );
        for end in 0..step.len() {
            assert_eq!(display(&step[..end]), &step[..end]);
        }
    }

    #[test]
    fn title_is_literal_and_cannot_create_a_link_or_image() {
        let source = r#"::browser-complete{title="检查 \"docs\" } ![photo](a.png) **ok**"}"#;
        let rendered = display(source);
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
            r#"::browser-complete{title=123}"#.into(),
            r#":codex-annotation{index="oops"}"#.into(),
            r#":codex-annotation{index="1" id="unfinished"#.into(),
            r#"::unrecognized{title="Unknown"}"#.into(),
            r#"::browser-complete{title="Bad\nline"}"#.into(),
            r#"::browser-complete{title="A" title="B"}"#.into(),
        ] {
            assert_eq!(display(&text), text);
        }
    }
}
