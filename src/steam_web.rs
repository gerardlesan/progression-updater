use crate::state_store::WorkshopItemMeta;
use anyhow::{Context, Result};
use chrono::Utc;
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::time::Duration;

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
            .user_agent("ProgressionUpdater/0.1")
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
        let mut live: HashMap<u64, WorkshopItemMeta> = HashMap::new();
        let mut dead: HashSet<u64> = HashSet::new();

        for chunk in workshop_ids.chunks(100) {
            let mut form: Vec<(String, String)> = Vec::with_capacity(chunk.len() + 1);
            form.push(("itemcount".to_string(), chunk.len().to_string()));
            for (i, wid) in chunk.iter().enumerate() {
                form.push((format!("publishedfileids[{i}]"), wid.to_string()));
            }

            let resp: PublishedFileDetailsEnvelope = self
                .http
                .post(FILE_DETAILS_URL)
                .form(&form)
                .send()
                .context("Steam GetPublishedFileDetails request failed")?
                .error_for_status()
                .context("Steam GetPublishedFileDetails returned HTTP error")?
                .json()
                .context("failed parsing Steam GetPublishedFileDetails JSON")?;

            let now = Utc::now();
            for item in resp.response.publishedfiledetails {
                let Ok(wid) = item.publishedfileid.parse::<u64>() else {
                    continue;
                };
                if item.result != 1 {
                    dead.insert(wid);
                    continue;
                }
                let file_size = item
                    .file_size
                    .as_deref()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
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
                        fetched_at: now,
                    },
                );
            }
        }

        Ok((live, dead))
    }

    /// Downloads a preview image to `dest` atomically if not already cached.
    pub fn download_thumbnail(&self, url: &str, dest: &Path) -> Result<()> {
        if dest.is_file() {
            return Ok(());
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = self
            .http
            .get(url)
            .send()
            .with_context(|| format!("failed fetching thumbnail {url}"))?
            .error_for_status()
            .with_context(|| format!("thumbnail HTTP error for {url}"))?
            .bytes()
            .context("failed reading thumbnail bytes")?;

        let tmp = dest.with_extension("img.tmp");
        fs::write(&tmp, &bytes)?;
        fs::rename(&tmp, dest)?;
        Ok(())
    }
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
    file_size: Option<String>,
    time_updated: Option<i64>,
    time_created: Option<i64>,
    subscriptions: Option<u64>,
    tags: Option<Vec<WorkshopTag>>,
    creator: Option<String>,
}

#[derive(Deserialize)]
struct WorkshopTag {
    tag: String,
}
