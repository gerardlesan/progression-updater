use super::{XmlInspection, may_require_gates};
use crate::model::ids::PackageSet;
use crate::util::xml::strip_bom;
use quick_xml::Reader;
use quick_xml::events::Event;

/// One open element of a patch file. An element with an `<xpath>` child is a
/// patch operation; it is classified when it closes, once its whole value has
/// been read (the value may hold `<li Class="CompProperties_…"/>` entries or
/// `<thingClass>` overrides).
#[derive(Default)]
struct PatchFrame {
    xpath: Option<String>,
    comp_classes: Vec<String>,
    custom_type_fields: Vec<String>,
    /// The value carries a `<parts>` list (new body parts).
    adds_parts: bool,
}

/// Whether an xpath addresses a body's `parts` list or an entry of it, where
/// adding or removing changes the index of every later part.
fn targets_part_list(xpath_lower: &str) -> bool {
    let mut steps = xpath_lower.trim().rsplit('/');
    match (steps.next(), steps.next()) {
        (Some("parts"), _) => true,
        (Some(last), Some("parts")) => last.starts_with("li"),
        _ => false,
    }
}

/// Classifies a patch file's operations (see [`PatchFrame`]). Returns `true`
/// if `quick_xml` reported a syntax error while parsing. A staying mod's
/// patches are never read as dependencies: they are conditional on content
/// (`PatchOperationFindMod` by mod name, `PatchOperationConditional` by
/// xpath), and one aimed at a removed mod just stops applying.
pub(super) fn parse_patches_xml(raw: &str, active: &PackageSet, out: &mut XmlInspection) -> bool {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut frames: Vec<PatchFrame> = Vec::new();
    // Lowercased names of the open elements, innermost last.
    let mut tags: Vec<String> = Vec::new();
    // While set, everything at or below this element depth is skipped (`MayRequire` unmet).
    let mut skipped_from: Option<usize> = None;
    let mut buf = Vec::new();

    // A comp a patch operation adds (`<li Class="CompProperties_…">`).
    let note_class = |e: &quick_xml::events::BytesStart<'_>, frame: Option<&mut PatchFrame>| {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref().eq_ignore_ascii_case(b"class") {
                let v = String::from_utf8_lossy(&attr.value).into_owned();
                if v.contains("CompProperties")
                    && let Some(frame) = frame
                {
                    frame.comp_classes.push(v);
                    return;
                }
            }
        }
    };

    loop {
        buf.clear();
        let event = reader.read_event_into(&mut buf);
        let (start, empty) = match &event {
            Ok(Event::Start(e)) => (Some(e.clone()), false),
            Ok(Event::Empty(e)) => (Some(e.clone()), true),
            _ => (None, false),
        };
        if let Some(e) = start {
            let depth = tags.len() + 1;
            if skipped_from.is_none() && may_require_gates(&e, active).is_none() && !empty {
                skipped_from = Some(depth);
            }
            if skipped_from.is_none() {
                note_class(&e, frames.last_mut());
            }
            if empty {
                continue;
            }
            let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
            if tag == "parts"
                && skipped_from.is_none()
                && let Some(frame) = frames.last_mut()
            {
                frame.adds_parts = true;
            }
            tags.push(tag);
            frames.push(PatchFrame::default());
            continue;
        }
        match event {
            Ok(Event::Text(e)) if skipped_from.is_none() => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                let text = text.trim();
                let tag = tags.last().map(String::as_str).unwrap_or("");
                // The text's own element is the innermost frame; the operation
                // an `<xpath>` describes is the frame around it.
                let n = frames.len();
                if tag == "xpath" && n >= 2 {
                    frames[n - 2].xpath.get_or_insert_with(String::new).push_str(text);
                } else if tag.ends_with("class") && n >= 1 {
                    if tag == "compclass" {
                        frames[n - 1].comp_classes.push(text.to_string());
                    } else if is_custom_comp_class(text) {
                        frames[n - 1].custom_type_fields.push(format!("{tag} {text}"));
                    }
                }
            }
            Ok(Event::End(_)) => {
                let depth = tags.len();
                tags.pop();
                let frame = frames.pop();
                if skipped_from == Some(depth) {
                    skipped_from = None;
                    continue;
                }
                if skipped_from.is_some() {
                    continue;
                }
                if let Some(frame) = frame {
                    match frame.xpath {
                        Some(ref xpath) => classify_patch_operation(xpath, &frame, out),
                        // Not an operation: hand what it held to the enclosing one.
                        None => {
                            if let Some(parent) = frames.last_mut() {
                                parent.comp_classes.extend(frame.comp_classes);
                                parent.custom_type_fields.extend(frame.custom_type_fields);
                                parent.adds_parts |= frame.adds_parts;
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) => return false,
            Err(_) => return true,
            _ => {}
        }
    }
}

fn classify_patch_operation(xpath: &str, frame: &PatchFrame, out: &mut XmlInspection) {
    let lower = xpath.to_ascii_lowercase();
    if lower.contains("bodydef") && (frame.adds_parts || targets_part_list(&lower)) {
        out.body_patch_ops += 1;
    }
    let structural_note = if let Some(custom) = frame.comp_classes.iter().find(|c| is_custom_comp_class(c)) {
        Some(format!("Patch injects custom comp ({custom})"))
    } else if !frame.comp_classes.is_empty() {
        out.vanilla_comp_patch_ops += 1;
        None
    } else if let Some(field) = frame.custom_type_fields.first() {
        Some(format!("Patch sets a custom type ({field})"))
    } else if ["/thingclass", "/hediffclass", "/worldobjectclass", "/genes", "/hediffgivers"]
        .iter()
        .any(|k| lower.contains(k))
    {
        Some(format!("Structural XML patch ({})", short_xpath(xpath)))
    } else {
        if !lower.is_empty() {
            out.scalar_patch_ops += 1;
        }
        None
    };
    if let Some(note) = structural_note {
        out.custom_structural_patch_ops += 1;
        if out.structural_patch_notes.len() < 4 {
            out.structural_patch_notes.push(note);
        }
    }
}

fn is_custom_comp_class(cls: &str) -> bool {
    if !cls.contains('.') {
        return false;
    }
    !cls.starts_with("RimWorld.") && !cls.starts_with("Verse.")
}

fn short_xpath(xpath: &str) -> String {
    let trimmed = xpath.trim();
    if trimmed.chars().count() <= 48 {
        trimmed.to_string()
    } else {
        let tail: String = trimmed
            .chars()
            .rev()
            .take(45)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("…{tail}")
    }
}

