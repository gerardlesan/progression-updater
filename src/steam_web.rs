use crate::app_meta::APP_VERSION;
use crate::state_store::WorkshopItemMeta;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use reqwest::blocking::Client;
use serde::{Deserialize, Deserializer};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MAX_THUMBNAIL_BYTES: u64 = 10 * 1024 * 1024;

const COLLECTION_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetCollectionDetails/v1/";
const FILE_DETAILS_URL: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";

#[derive(Clone)]
pub struct SteamWebClient {
    http: Client,
}

impl SteamWebClient {
    pub fn new() -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(25))
            .user_agent(format!("ProgressionUpdater/{APP_VERSION}"))
            .build()
            .context("failed building HTTP client")?;
        Ok(Self { http })
    }

    /// Recursively expands all Steam Workshop collections (`filetype == 2`)
    /// into the deduplicated set of child mod Workshop IDs (`filetype == 0`).
    pub fn fetch_collections_recursive(&self, root_collection_ids: &[u64]) -> Result<Vec<u64>> {
        let mut queue: VecDeque<u64> = root_collection_ids.iter().copied().collect();
        let mut visited_collections: HashSet<u64> = HashSet::new();
        let mut mod_ids: Vec<u64> = Vec::new();
        let mut seen_mods: HashSet<u64> = HashSet::new();

        while !queue.is_empty() {
            let mut batch = Vec::new();
            while batch.len() < 20 {
                let Some(cid) = queue.pop_front() else {
                    break;
                };
                if visited_collections.insert(cid) {
                    batch.push(cid);
                }
            }
            if batch.is_empty() {
                break;
            }

            let mut form: Vec<(String, String)> = Vec::with_capacity(batch.len() + 1);
            form.push(("collectioncount".to_string(), batch.len().to_string()));
            for (i, cid) in batch.iter().enumerate() {
                form.push((format!("publishedfileids[{i}]"), cid.to_string()));
            }

            let resp: CollectionDetailsEnvelope = self
                .http
                .post(COLLECTION_URL)
                .form(&form)
                .send()
                .context("Steam GetCollectionDetails request failed")?
                .error_for_status()
                .context("Steam GetCollectionDetails returned HTTP error")?
                .json()
                .context("failed parsing Steam GetCollectionDetails JSON")?;

            for detail in resp.response.collectiondetails {
                if detail.result != 1 {
                    continue;
                }
                for child in detail.children.unwrap_or_default() {
                    let Ok(id) = child.publishedfileid.parse::<u64>() else {
                        continue;
                    };
                    match child.filetype {
                        2 => {
                            if !visited_collections.contains(&id) {
                                queue.push_back(id);
                            }
                        }
                        0 => {
                            if seen_mods.insert(id) {
                                mod_ids.push(id);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(mod_ids)
    }

    /// Fetches Workshop item details in batches of 100.
    /// Returns `(live_items_by_id, dead_ids)` where live items have `result == 1`.
    pub fn fetch_file_details(
        &self,
        workshop_ids: &[u64],
    ) -> Result<(HashMap<u64, WorkshopItemMeta>, HashSet<u64>)> {
        self.fetch_file_details_with_progress(workshop_ids, |_, _| {})
    }

    /// Like [`Self::fetch_file_details`], calling `on_batch(completed, total)` after each batch.
    /// Fetches batches with bounded concurrency (up to 4 workers) so large modpacks load quickly.
    pub fn fetch_file_details_with_progress<F>(
        &self,
        workshop_ids: &[u64],
        mut on_batch: F,
    ) -> Result<(HashMap<u64, WorkshopItemMeta>, HashSet<u64>)>
    where
        F: FnMut(usize, usize),
    {
        if workshop_ids.is_empty() {
            return Ok((HashMap::new(), HashSet::new()));
        }

        let chunks: Vec<&[u64]> = workshop_ids.chunks(100).collect();
        let total_batches = chunks.len();
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let worker_count = total_batches.min(6);
        let (tx, rx) = std::sync::mpsc::channel::<Result<(HashMap<u64, WorkshopItemMeta>, HashSet<u64>)>>();

        let mut live: HashMap<u64, WorkshopItemMeta> = HashMap::new();
        let mut dead: HashSet<u64> = HashSet::new();

        std::thread::scope(|scope| -> Result<()> {
            for _ in 0..worker_count {
                let tx = tx.clone();
                let chunks = &chunks;
                let next_idx = &next_idx;
                let http = &self.http;
                scope.spawn(move || {
                    loop {
                        let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= chunks.len() {
                            break;
                        }
                        let res = fetch_one_details_chunk(http, chunks[i]);
                        let _ = tx.send(res);
                    }
                });
            }
            drop(tx);

            let mut completed = 0usize;
            for res in rx {
                let (chunk_live, chunk_dead) = res?;
                live.extend(chunk_live);
                dead.extend(chunk_dead);
                completed += 1;
                on_batch(completed, total_batches);
            }
            Ok(())
        })?;

        Ok((live, dead))
    }

    /// Downloads a preview image to `dest` atomically if not already cached,
    /// capped at 10 MiB to prevent unbounded memory growth on hostile/corrupt URLs.
    pub fn download_thumbnail(&self, url: &str, dest: &Path) -> Result<()> {
        if dest.is_file() {
            return Ok(());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let resp = self
            .http
            .get(url)
            .send()
            .with_context(|| format!("failed fetching thumbnail {url}"))?
            .error_for_status()
            .with_context(|| format!("thumbnail HTTP error for {url}"))?;
        if let Some(len) = resp.content_length()
            && len > MAX_THUMBNAIL_BYTES
        {
            bail!("thumbnail exceeds 10 MiB limit ({len} bytes)");
        }
        let mut bytes = Vec::with_capacity(
            resp.content_length()
                .map(|n| n.min(MAX_THUMBNAIL_BYTES) as usize)
                .unwrap_or(64 * 1024),
        );
        resp.take(MAX_THUMBNAIL_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("failed reading thumbnail bytes")?;
        if bytes.len() as u64 > MAX_THUMBNAIL_BYTES {
            bail!("thumbnail stream exceeded 10 MiB limit");
        }

        crate::atomic_fs::atomic_write(dest, &bytes, false)
            .with_context(|| format!("failed saving thumbnail to {}", dest.display()))?;
        Ok(())
    }

    /// Resolves a Steam64 ID to a public display name via Steam's lightweight
    /// miniprofile JSON endpoint. Returns `None` on network errors or rate limits.
    pub fn fetch_persona_name(&self, creator_steam_id: &str) -> Option<String> {
        const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;
        let sid64 = creator_steam_id.trim().parse::<u64>().ok()?;
        let account_id = sid64.checked_sub(STEAM_ID64_BASE)?;
        let url = format!("https://steamcommunity.com/miniprofile/{account_id}/json");
        let resp: MiniProfileResponse = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(6))
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        resp.persona_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// Fills `creator_name` on `target_wids` inside `items` using `known_creators`
    /// (already mapped from local `About.xml` / cache) first, falling back to
    /// [`Self::fetch_persona_name`] once per unique unknown creator SteamID.
    /// Returns the Workshop IDs whose `creator_name` was newly populated.
    pub fn resolve_missing_authors(
        &self,
        items: &mut HashMap<u64, Arc<WorkshopItemMeta>>,
        target_wids: &[u64],
        known_creators: &mut HashMap<String, String>,
    ) -> Vec<u64> {
        let mut updated = Vec::new();
        let mut failed_sids: HashSet<String> = HashSet::new();
        for &wid in target_wids {
            let Some(meta) = items.get(&wid) else {
                continue;
            };
            if meta
                .creator_name
                .as_deref()
                .is_some_and(|n| !n.trim().is_empty())
            {
                continue;
            }
            let Some(sid) = meta.creator_steam_id.clone() else {
                continue;
            };
            let resolved = if let Some(name) = known_creators.get(&sid) {
                Some(name.clone())
            } else if failed_sids.contains(&sid) {
                None
            } else if let Some(name) = self.fetch_persona_name(&sid) {
                known_creators.insert(sid.clone(), name.clone());
                Some(name)
            } else {
                failed_sids.insert(sid);
                None
            };
            if let Some(name) = resolved
                && let Some(m) = items.get_mut(&wid)
            {
                Arc::make_mut(m).creator_name = Some(name);
                updated.push(wid);
            }
        }
        updated
    }
}

fn fetch_one_details_chunk(
    http: &Client,
    chunk: &[u64],
) -> Result<(HashMap<u64, WorkshopItemMeta>, HashSet<u64>)> {
    let mut form: Vec<(String, String)> = Vec::with_capacity(chunk.len() + 1);
    form.push(("itemcount".to_string(), chunk.len().to_string()));
    for (i, wid) in chunk.iter().enumerate() {
        form.push((format!("publishedfileids[{i}]"), wid.to_string()));
    }

    let resp: PublishedFileDetailsEnvelope = http
        .post(FILE_DETAILS_URL)
        .form(&form)
        .send()
        .context("Steam GetPublishedFileDetails request failed")?
        .error_for_status()
        .context("Steam GetPublishedFileDetails returned HTTP error")?
        .json()
        .context("failed parsing Steam GetPublishedFileDetails JSON")?;

    let mut live: HashMap<u64, WorkshopItemMeta> = HashMap::new();
    let mut dead: HashSet<u64> = HashSet::new();
    let now = Utc::now();

    for item in resp.response.publishedfiledetails {
        let Ok(wid) = item.publishedfileid.parse::<u64>() else {
            continue;
        };
        if item.result != 1 {
            dead.insert(wid);
            continue;
        }
        let file_size = item.file_size.unwrap_or(0);
        let tags = item
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.tag)
            .collect();
        let preview_url = item.preview_url.filter(|u| !u.trim().is_empty());

        live.insert(
            wid,
            WorkshopItemMeta {
                workshop_id: wid,
                title: item
                    .title
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("Workshop #{wid}")),
                description: item.description.unwrap_or_default(),
                preview_url,
                file_size,
                time_updated: item.time_updated.unwrap_or(0),
                time_created: item.time_created.unwrap_or(0),
                subscriptions: item.subscriptions.unwrap_or(0),
                tags,
                creator_steam_id: item.creator,
                creator_name: None,
                content_manifest: item
                    .hcontent_file
                    .filter(|m| !m.is_empty() && m != "0"),
                fetched_at: now,
            },
        );
    }

    Ok((live, dead))
}

#[derive(Deserialize)]
struct CollectionDetailsEnvelope {
    response: CollectionDetailsResponse,
}

#[derive(Deserialize)]
struct CollectionDetailsResponse {
    #[serde(default)]
    collectiondetails: Vec<CollectionDetail>,
}

#[derive(Deserialize)]
struct CollectionDetail {
    result: i32,
    children: Option<Vec<CollectionChild>>,
}

#[derive(Deserialize)]
struct CollectionChild {
    publishedfileid: String,
    filetype: i32,
}

#[derive(Deserialize)]
struct PublishedFileDetailsEnvelope {
    response: PublishedFileDetailsResponse,
}

#[derive(Deserialize)]
struct PublishedFileDetailsResponse {
    #[serde(default)]
    publishedfiledetails: Vec<PublishedFileDetail>,
}

#[derive(Deserialize)]
struct PublishedFileDetail {
    publishedfileid: String,
    result: i32,
    title: Option<String>,
    description: Option<String>,
    preview_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    file_size: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_manifest")]
    hcontent_file: Option<String>,
    time_updated: Option<i64>,
    time_created: Option<i64>,
    subscriptions: Option<u64>,
    tags: Option<Vec<WorkshopTag>>,
    creator: Option<String>,
}

fn deserialize_opt_u64<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrU64 {
        Num(u64),
        Str(String),
    }

    let opt: Option<StringOrU64> = Option::deserialize(deserializer)?;
    Ok(match opt {
        Some(StringOrU64::Num(n)) => Some(n),
        Some(StringOrU64::Str(s)) => s.parse::<u64>().ok(),
        None => None,
    })
}

fn deserialize_opt_manifest<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrU64 {
        Str(String),
        Num(u64),
    }

    let opt: Option<StringOrU64> = Option::deserialize(deserializer)?;
    Ok(match opt {
        Some(StringOrU64::Str(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty() && trimmed != "0").then(|| trimmed.to_string())
        }
        Some(StringOrU64::Num(n)) if n != 0 => Some(n.to_string()),
        _ => None,
    })
}

#[derive(Deserialize)]
struct WorkshopTag {
    tag: String,
}

#[derive(Deserialize)]
struct MiniProfileResponse {
    persona_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hcontent_file_manifest_as_string_or_number_and_ignores_zero() {
        let json = r#"{
            "response": {
                "publishedfiledetails": [
                    { "publishedfileid": "1", "result": 1, "hcontent_file": "9876543210" },
                    { "publishedfileid": "2", "result": 1, "hcontent_file": 123456789 },
                    { "publishedfileid": "3", "result": 1, "hcontent_file": "0" },
                    { "publishedfileid": "4", "result": 1 }
                ]
            }
        }"#;
        let env: PublishedFileDetailsEnvelope = serde_json::from_str(json).unwrap();
        let manifests: Vec<Option<String>> = env
            .response
            .publishedfiledetails
            .into_iter()
            .map(|d| d.hcontent_file)
            .collect();
        assert_eq!(
            manifests,
            vec![
                Some("9876543210".into()),
                Some("123456789".into()),
                None,
                None,
            ]
        );
    }
}
