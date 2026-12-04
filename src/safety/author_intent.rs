//! Layer 4: Parses author statements in `About.xml` / Steam Workshop
//! descriptions for explicit mid-save removal guidance, carefully separating
//! "safe to add" from "safe to remove" so phrases like
//! `"Safe to add, NOT safe to remove"` never false-positive.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorRemovalNote {
    /// Author explicitly warns against removing mid-save (safety floor).
    ExplicitlyUnsafe { quote: String },
    /// Author notes caveats / cleanup steps / minor issues on removal.
    Caution { quote: String },
    /// Author explicitly states the mod is safe to remove mid-save.
    ExplicitlySafe { quote: String },
}

/// Inspects a mod's Workshop description and `About.xml` description for
/// author-stated mid-save removal guidance.
pub fn detect_author_removal_note(
    workshop_desc: Option<&str>,
    about_desc: Option<&str>,
) -> Option<AuthorRemovalNote> {
    let mut best_safe: Option<String> = None;
    let mut best_caution: Option<String> = None;

    for raw in [workshop_desc, about_desc].into_iter().flatten() {
        if raw.trim().is_empty() {
            continue;
        }
        let cleaned = strip_bbcode_and_html(raw);
        for segment in split_clauses(&cleaned) {
            let trimmed = segment.trim();
            if trimmed.len() < 6 || trimmed.len() > 260 {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            // Must actually talk about removing/uninstalling (not merely adding).
            if !mentions_removal(&lower) {
                continue;
            }
            if is_explicit_unsafe(&lower) {
                return Some(AuthorRemovalNote::ExplicitlyUnsafe {
                    quote: truncate_quote(trimmed),
                });
            }
            if is_caution_removal(&lower) {
                if best_caution.is_none() {
                    best_caution = Some(truncate_quote(trimmed));
                }
            } else if is_explicit_safe(&lower) && best_safe.is_none() {
                best_safe = Some(truncate_quote(trimmed));
            }
        }
    }

    if let Some(quote) = best_caution {
        return Some(AuthorRemovalNote::Caution { quote });
    }
    best_safe.map(|quote| AuthorRemovalNote::ExplicitlySafe { quote })
}

fn mentions_removal(lower: &str) -> bool {
    lower.contains("remove")
        || lower.contains("removing")
        || lower.contains("removal")
        || lower.contains("uninstall")
        || lower.contains("disable mid")
}

fn is_explicit_unsafe(lower: &str) -> bool {
    const UNSAFE_PHRASES: &[&str] = &[
        "not safe to remove",
        "unsafe to remove",
        "not safe to uninstall",
        "unsafe to uninstall",
        "cannot be removed",
        "can't be removed",
        "cant be removed",
        "cannot be safely removed",
        "can't be safely removed",
        "do not remove",
        "don't remove",
        "dont remove",
        "never remove",
        "not removable",
        "not mid-save removable",
        "not save-game removable",
        "not safe to add or remove",
        "not safe to add/remove",
        "removing will break",
        "removing this mod will break",
        "removing may corrupt",
        "removing will corrupt",
        "safe to remove: no",
        "safe to remove?: no",
        "safe to remove? no",
        "safe to remove - no",
        "removable mid-save: no",
        "safe to remove mid-save: no",
        "safe to remove mid save: no",
        "safe to remove mid-game: no",
        "safe to remove mid game: no",
    ];
    if UNSAFE_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    // Q&A pattern on one line: "Can I remove this mid-save? No."
    if (lower.contains("remove") || lower.contains("uninstall"))
        && (lower.contains("? no") || lower.contains("? nope") || lower.contains("? probably not"))
    {
        return true;
    }
    // Negated "safe" right before "remove" in the same clause, e.g. "not really safe to remove"
    if let Some(pos) = lower.find("safe to remove").or_else(|| lower.find("safe to uninstall")) {
        let before = &lower[..pos];
        let window = before.chars().rev().take(24).collect::<String>();
        let window: String = window.chars().rev().collect();
        if window.contains("not ")
            || window.contains("isn't ")
            || window.contains("isnt ")
            || window.contains("no longer ")
            || window.contains("never ")
            || window.contains("hardly ")
        {
            return true;
        }
    }
    false
}

fn is_caution_removal(lower: &str) -> bool {
    const CAUTION_PHRASES: &[&str] = &[
        "remove with caution",
        "remove at your own risk",
        "might cause errors",
        "may cause errors",
        "will cause red errors",
        "one-time error",
        "one time error",
        "safe to remove, but",
        "safe to remove if",
        "safe to remove once",
        "safe to remove after",
        "destroy all",
        "before removing",
        "prior to removing",
        "probably safe to remove",
        "mostly safe to remove",
        "should be safe to remove",
    ];
    CAUTION_PHRASES.iter().any(|p| lower.contains(p))
}

fn is_explicit_safe(lower: &str) -> bool {
    const SAFE_PHRASES: &[&str] = &[
        "safe to remove",
        "safe to uninstall",
        "safe to add and remove",
        "safe to add or remove",
        "safe to add/remove",
        "safe to add & remove",
        "safe to add/remove mid-save",
        "can be safely removed",
        "can safely be removed",
        "safely removable",
        "safe mid-save removal",
        "safe to remove: yes",
        "safe to remove?: yes",
        "safe to remove? yes",
    ];
    if SAFE_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    if (lower.contains("remove") || lower.contains("uninstall")) && lower.contains("? yes") {
        return true;
    }
    false
}

fn strip_bbcode_and_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_bracket = false;
    let mut in_angle = false;
    for ch in raw.chars() {
        match ch {
            '[' => in_bracket = true,
            ']' if in_bracket => {
                in_bracket = false;
                out.push(' ');
            }
            '<' => in_angle = true,
            '>' if in_angle => {
                in_angle = false;
                out.push(' ');
            }
            _ if !in_bracket && !in_angle => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Splits text into line/sentence/semicolon clauses while keeping short Q&A pairs
/// (`Safe to remove? No`) together on the same line.
fn split_clauses(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Keep a single short Q&A line intact so `? Yes` / `? No` stays with its question.
        if line.len() <= 140 && line.contains('?') {
            out.push(line);
            continue;
        }
        for part in line.split(['.', ';', '!', '\n']) {
            let p = part.trim();
            if !p.is_empty() {
                out.push(p);
            }
        }
    }
    out
}

fn truncate_quote(s: &str) -> String {
    let normalized: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= 120 {
        normalized
    } else {
        let mut cut: String = normalized.chars().take(117).collect();
        cut.push('…');
        cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_safe_to_add_but_unsafe_to_remove() {
        let desc = "[b]FAQ[/b]\nSafe to add to an existing save, NOT safe to remove mid-save.";
        assert!(matches!(
            detect_author_removal_note(Some(desc), None),
            Some(AuthorRemovalNote::ExplicitlyUnsafe { .. })
        ));
    }

    #[test]
    fn recognizes_qa_unsafe_and_safe() {
        assert!(matches!(
            detect_author_removal_note(Some("Q: Safe to remove mid-save? No, it adds factions."), None),
            Some(AuthorRemovalNote::ExplicitlyUnsafe { .. })
        ));
        assert!(matches!(
            detect_author_removal_note(Some("Safe to add and remove at any time."), None),
            Some(AuthorRemovalNote::ExplicitlySafe { .. })
        ));
        assert!(matches!(
            detect_author_removal_note(Some("Should be safe to remove after destroying all benches."), None),
            Some(AuthorRemovalNote::Caution { .. })
        ));
    }

    #[test]
    fn ignores_safe_to_add_only() {
        assert_eq!(
            detect_author_removal_note(Some("Safe to add to existing saves!"), None),
            None
        );
    }
}
