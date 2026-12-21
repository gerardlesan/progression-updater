//! Lenient XML helpers shared across RimWorld, Steam, and safety parsers.

use crate::util::fs::find_about_xml;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs;
use std::path::Path;

/// Strips a leading UTF-8 BOM if present.
pub fn strip_bom(raw: &str) -> &str {
    raw.strip_prefix('\u{feff}').unwrap_or(raw)
}

/// Leniently unwinds an XML tag stack to the nearest matching ancestor.
pub fn unwind_tag_stack(stack: &mut Vec<String>, tag: &str) {
    if let Some(pos) = stack.iter().rposition(|t| t == tag) {
        stack.truncate(pos);
    } else {
        stack.pop();
    }
}

/// Reads just the `<name>` element from `<mod_dir>/About/About.xml`, if present.
pub fn read_about_name(mod_dir: &Path) -> Option<String> {
    let path = find_about_xml(mod_dir)?;
    let raw = fs::read_to_string(path).ok()?;
    let mut reader = Reader::from_str(strip_bom(&raw));
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                stack.push(String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase());
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                unwind_tag_stack(&mut stack, &tag);
            }
            Ok(Event::Text(e))
                if stack.len() == 2 && stack[0] == "modmetadata" && stack[1] == "name" =>
            {
                let text = e.unescape().ok()?.trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}
