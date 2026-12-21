//! Steam Workshop URL parsing and normalization helpers.

fn extract_workshop_id(raw: &str) -> Option<&str> {
    if let Some(rest) = raw.strip_prefix("steam://url/CommunityFilePage/") {
        let len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        return (len > 0).then_some(&rest[..len]);
    }
    let inner = raw.strip_prefix("steam://openurl/").unwrap_or(raw);
    let host_and_path = inner
        .strip_prefix("https://")
        .or_else(|| inner.strip_prefix("http://"))?;
    let host_and_path = host_and_path.strip_prefix("www.").unwrap_or(host_and_path);
    let rest = host_and_path
        .strip_prefix("steamcommunity.com/sharedfiles/filedetails/")
        .or_else(|| host_and_path.strip_prefix("steamcommunity.com/workshop/filedetails/"))?;
    let query = rest.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("id=") {
            let len = val.bytes().take_while(|b| b.is_ascii_digit()).count();
            if len > 0 {
                return Some(&val[..len]);
            }
        }
    }
    None
}

/// Converts Steam Workshop URLs (HTTPS or `steam://`) into native
/// `steam://url/CommunityFilePage/<id>` URIs so they open inside the Steam
/// client, while keeping other `steam://` or `http(s)://` links intact.
pub fn normalize_workshop_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(id) = extract_workshop_id(trimmed) {
        return Some(format!("steam://url/CommunityFilePage/{id}"));
    }
    if trimmed.starts_with("steam://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
    {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::normalize_workshop_url;

    #[test]
    fn normalizes_steam_protocol_urls() {
        assert_eq!(
            normalize_workshop_url("steam://url/CommunityFilePage/2009463077").as_deref(),
            Some("steam://url/CommunityFilePage/2009463077")
        );
        assert_eq!(
            normalize_workshop_url(
                "steam://openurl/https://steamcommunity.com/sharedfiles/filedetails/?id=2009463077"
            )
            .as_deref(),
            Some("steam://url/CommunityFilePage/2009463077")
        );
        assert_eq!(
            normalize_workshop_url("https://steamcommunity.com/sharedfiles/filedetails/?id=123")
                .as_deref(),
            Some("steam://url/CommunityFilePage/123")
        );
        assert_eq!(
            normalize_workshop_url(
                "http://www.steamcommunity.com/workshop/filedetails/?searchtext=foo&id=456#top"
            )
            .as_deref(),
            Some("steam://url/CommunityFilePage/456")
        );
        assert_eq!(
            normalize_workshop_url("https://github.com/example/mod").as_deref(),
            Some("https://github.com/example/mod")
        );
        assert_eq!(normalize_workshop_url("not-a-url"), None);
    }
}
