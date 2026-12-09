pub const APP_NAME: &str = "Progression Updater";
pub const APP_SLUG: &str = "progressionupdt";
pub const APP_VERSION: &str = "1.11";
pub const RIMWORLD_APP_ID: u32 = 294100;

pub const DEFAULT_COLLECTION_IDS: &[u64] = &[3521297585, 3521319712, 3637541646];

pub fn is_protected_package_id(package_id: &str) -> bool {
    let lower = package_id.trim().to_ascii_lowercase();
    lower == "ludeon.rimworld" || lower.starts_with("ludeon.rimworld.")
}

pub fn workshop_url(workshop_id: u64) -> String {
    format!("steam://url/CommunityFilePage/{workshop_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_core_and_dlcs() {
        assert!(is_protected_package_id("ludeon.rimworld"));
        assert!(is_protected_package_id("Ludeon.RimWorld.Biotech"));
        assert!(is_protected_package_id("ludeon.rimworld.odyssey"));
        assert!(!is_protected_package_id("brrainz.harmony"));
        assert!(!is_protected_package_id("unlimitedhugs.allowtool"));
    }

    #[test]
    fn builds_steam_client_workshop_uri() {
        assert_eq!(
            workshop_url(2009463077),
            "steam://url/CommunityFilePage/2009463077"
        );
    }
}
