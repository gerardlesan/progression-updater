#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BbBlock {
    Heading(String),
    Paragraph(String),
    Bullet(String),
    Quote(String),
    Divider,
}

/// Converts Steam Workshop BBCode descriptions into clean readable blocks
/// so the preview sidebar displays crisp headings, lists, and paragraphs
/// without raw `[h1]`, `[b]`, `[url=...]`, or `[img]` markup clutter.
pub fn parse_bbcode(input: &str) -> Vec<BbBlock> {
    if input.trim().is_empty() {
        return Vec::new();
    }

    // Normalize line endings
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut blocks: Vec<BbBlock> = Vec::new();
    let mut current_para = String::new();

    let flush_para = |para: &mut String, out: &mut Vec<BbBlock>| {
        let trimmed = para.trim();
        if !trimmed.is_empty() {
            out.push(BbBlock::Paragraph(trimmed.to_string()));
        }
        para.clear();
    };

    // Pre-split inline list items `[*]` onto their own lines
    let expanded = normalized
        .replace("[*]", "\n[*]")
        .replace("[hr][/hr]", "\n[hr]\n")
        .replace("[HR][/HR]", "\n[hr]\n");

    for raw_line in expanded.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush_para(&mut current_para, &mut blocks);
            continue;
        }

        let lower = line.to_ascii_lowercase();
        if lower == "[hr]" || lower == "---" {
            flush_para(&mut current_para, &mut blocks);
            blocks.push(BbBlock::Divider);
            continue;
        }

        if let Some(heading) = extract_wrapped_tag(line, "h1")
            .or_else(|| extract_wrapped_tag(line, "h2"))
            .or_else(|| extract_wrapped_tag(line, "h3"))
        {
            flush_para(&mut current_para, &mut blocks);
            let clean = strip_inline_tags(&heading);
            if !clean.is_empty() {
                blocks.push(BbBlock::Heading(clean));
            }
            continue;
        }

        if lower.starts_with("[*]") {
            flush_para(&mut current_para, &mut blocks);
            let clean = strip_inline_tags(&line[3..]);
            if !clean.is_empty() {
                blocks.push(BbBlock::Bullet(clean));
            }
            continue;
        }

        if let Some(quoted) = extract_wrapped_tag(line, "quote") {
            flush_para(&mut current_para, &mut blocks);
            let clean = strip_inline_tags(&quoted);
            if !clean.is_empty() {
                blocks.push(BbBlock::Quote(clean));
            }
            continue;
        }

        let clean = strip_inline_tags(line);
        if clean.is_empty() {
            continue;
        }
        if !current_para.is_empty() {
            current_para.push(' ');
        }
        current_para.push_str(&clean);
    }

    flush_para(&mut current_para, &mut blocks);
    blocks
}

fn extract_wrapped_tag(line: &str, tag: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let open = format!("[{tag}");
    let close = format!("[/{tag}]");
    if !lower.starts_with(&open) {
        return None;
    }
    let open_end = line.find(']')?;
    let body = &line[open_end + 1..];
    let body_lower = body.to_ascii_lowercase();
    if let Some(close_pos) = body_lower.rfind(&close) {
        Some(body[..close_pos].trim().to_string())
    } else {
        Some(body.trim().to_string())
    }
}

/// Strips Steam BBCode tags (`[b]`, `[i]`, `[u]`, `[url=...]text[/url]`, `[img]...[/img]`, etc.)
/// while keeping human-readable text. Operates strictly on UTF-8 byte indices (never mixing
/// byte offsets with char indices) and avoids intermediate `Vec<char>` allocations.
pub fn strip_inline_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    let len = input.len();

    while pos < len {
        let rest = &input[pos..];
        let Some(open_rel) = rest.find('[') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..open_rel]);
        let tag_start = pos + open_rel;
        let after_open = &input[tag_start + 1..];

        if let Some(close_rel) = after_open.find(']') {
            let tag_inner = &after_open[..close_rel];
            let after_close = tag_start + 1 + close_rel + 1;
            let tag_lower = tag_inner.to_ascii_lowercase();

            // Skip `[img]...[/img]` blocks entirely using byte offsets on the UTF-8 slice.
            if tag_lower == "img" {
                let tail = &input[after_close..];
                if let Some(end_img) = find_ascii_case_insensitive(tail, "[/img]") {
                    pos = after_close + end_img + 6;
                    continue;
                }
            }

            if is_known_bbcode_tag(&tag_lower) {
                pos = after_close;
                continue;
            }
        }

        // Not a recognized BBCode tag: keep the literal `[` and advance by 1 byte.
        out.push('[');
        pos = tag_start + 1;
    }

    // Collapse excessive whitespace
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Finds an ASCII needle inside `haystack` case-insensitively, returning the exact
/// UTF-8 byte offset without allocating a lowercased copy of `haystack`.
fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len())
        .position(|w| w.iter().zip(n).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

fn is_known_bbcode_tag(tag_lower: &str) -> bool {
    let name = tag_lower
        .trim_start_matches('/')
        .split(['=', ' '])
        .next()
        .unwrap_or("");
    matches!(
        name,
        "b" | "i"
            | "u"
            | "strike"
            | "s"
            | "spoiler"
            | "noparse"
            | "url"
            | "img"
            | "h1"
            | "h2"
            | "h3"
            | "list"
            | "olist"
            | "*"
            | "quote"
            | "code"
            | "table"
            | "tr"
            | "th"
            | "td"
            | "hr"
            | "color"
            | "size"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_bbcode_cleanly() {
        let raw = "[h1]Overview[/h1]\n[b]Great mod[/b] with [url=https://example.com]docs[/url].\n[img]https://cdn/pic.png[/img]\n[list][*]Fast[*]Clean[/list]\n[hr][/hr]\n[quote=Author]Works on 1.6[/quote]";
        let blocks = parse_bbcode(raw);
        assert_eq!(
            blocks,
            vec![
                BbBlock::Heading("Overview".into()),
                BbBlock::Paragraph("Great mod with docs.".into()),
                BbBlock::Bullet("Fast".into()),
                BbBlock::Bullet("Clean".into()),
                BbBlock::Divider,
                BbBlock::Quote("Works on 1.6".into()),
            ]
        );
    }

    #[test]
    fn handles_multibyte_utf8_inside_img_tags_without_corrupting_indices() {
        let raw = "Before [img]https://example.com/日本語—🔥.png[/img] After [b]日本語[/b] — done";
        assert_eq!(strip_inline_tags(raw), "Before After 日本語 — done");
    }
}
