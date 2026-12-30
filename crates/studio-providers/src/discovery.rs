//! Story discovery providers: Reddit (`scraper`), Firecrawl/Arctic Shift, EgoBrowser,
//! FallbackSourceProvider, and LocalFileSourceProvider.
//!
//! Mirrors `app/discovery.py`, `app/firecrawl_discovery.py`, and `app/ego_browser_discovery.py`.

use crate::adapters::base::{http_get, http_post_json_value};
use crate::contracts::{ProviderError, ProviderResult, SourceProvider, SourceStory};
use async_trait::async_trait;
use base64::Engine;
use regex::Regex;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use studio_core::config_loader::strip_url_credentials;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use url::Url;

pub const OLD_REDDIT_BASE_URL: &str = "https://old.reddit.com";
pub const NO_SLEEP_TOP_URL: &str = "https://old.reddit.com/r/nosleep/top/?sort=top&t=month";
pub const REDDIT_USER_AGENT: &str = "NightmareStudio/1.0 (local editorial source discovery)";
pub const FIRECRAWL_BASE: &str = "https://api.firecrawl.dev/v2";
pub const ARCTIC_SHIFT_POSTS_URL: &str = "https://arctic-shift.photon-reddit.com/api/posts/search";
pub const DEFAULT_EGO_PROFILE: &str = "Ngọc Minh";
pub const DEFAULT_EGO_LISTING_URL: &str = "https://old.reddit.com/r/nosleep/top/?sort=top&t=month";

const SKIP_TITLE_TOKENS: [&str; 2] = ["scary work stories", "read online"];
const DISCOVERY_QUERIES: [&str; 4] = [
    "site:creepypasta.com horror story forest tunnel night shift",
    "site:creepypasta.com abandoned house rules basement door",
    "site:creepypasta.com rural highway cabin woods entity",
    "site:creepypasta.com lighthouse ocean bunker stalking",
];

fn sequel_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:part|pt\.?)\s*(?:[2-9]|\d{2,}|ii|iii|iv|v|vi|final)\b|\bfinal\s+part\b|\[?\bupdate\b\]?:?|\booc\b)",
        )
        .unwrap_or_else(|e| panic!("invalid sequel regex: {e}"))
    })
}

fn ego_marker_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"NIGHTMARE_EGO_(STORY|ERROR)=([A-Za-z0-9+/=]+)")
            .unwrap_or_else(|e| panic!("invalid ego marker regex: {e}"))
    })
}

fn reddit_comments_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)/r/nosleep/comments/([a-z0-9]+)")
            .unwrap_or_else(|e| panic!("invalid reddit comments regex: {e}"))
    })
}

/// Collapse `www`/`old` Reddit post URLs (slug, query, fragment) into one canonical ID URL.
pub fn canonical_reddit_post_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(caps) = reddit_comments_regex().captures(trimmed) {
        if let Some(id) = caps.get(1) {
            return format!(
                "https://www.reddit.com/r/nosleep/comments/{}",
                id.as_str().to_ascii_lowercase()
            );
        }
    }
    trimmed
        .split('#')
        .next()
        .unwrap_or(trimmed)
        .split('?')
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// True when `title` does not look like a sequel/part-2/update/compilation post.
pub fn is_standalone_story(title: &str) -> bool {
    if sequel_regex().is_match(title) {
        return false;
    }
    let low = title.to_ascii_lowercase();
    !SKIP_TITLE_TOKENS.iter().any(|tok| low.contains(tok))
}

fn decode_basic_html_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ")
}

fn clean_nosleep_text(raw: &str) -> String {
    let unescaped = decode_basic_html_entities(raw)
        .replace('\u{200b}', "")
        .replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    for raw_line in unescaped.lines() {
        let s = raw_line.trim();
        if s.is_empty() {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push("");
            }
            continue;
        }
        if s.starts_with("http://")
            || s.starts_with("https://")
            || s.starts_with("Edit:")
            || s.starts_with("EDIT:")
        {
            continue;
        }
        lines.push(s);
    }
    lines.join("\n").trim().to_string()
}

fn clean_story_markdown(md: &str) -> String {
    let mut lines = Vec::new();
    for raw in md.lines() {
        let ln = raw.trim();
        if ln.is_empty() || ln.chars().count() <= 20 {
            continue;
        }
        if ln.starts_with("http")
            || ln.starts_with("![")
            || ln.starts_with("[![")
            || ln.starts_with("Share ")
            || ln.starts_with("Tweet ")
            || ln.starts_with("Pin ")
            || ln.starts_with("Copyright ")
            || ln.starts_with("Subscribe")
        {
            continue;
        }
        if ln.starts_with('[') && ln.contains("](") && ln.ends_with(')') {
            continue;
        }
        lines.push(ln);
        if lines.len() >= 260 {
            break;
        }
    }
    lines.join("\n").trim().to_string()
}

fn is_valid_story_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().trim_end_matches('/').to_ascii_lowercase();
    if matches!(
        host.as_str(),
        "reddit.com" | "www.reddit.com" | "old.reddit.com"
    ) && path.contains("/r/nosleep/comments/")
    {
        return true;
    }
    if matches!(host.as_str(), "creepypasta.com" | "www.creepypasta.com") && !path.is_empty() {
        return ![
            "/category/",
            "/tag/",
            "/author/",
            "/page/",
            "/submit",
            "/about",
            "/wiki",
        ]
        .iter()
        .any(|seg| path.contains(seg));
    }
    false
}

fn canonical_url_simple(url: &str) -> String {
    url.split('#')
        .next()
        .unwrap_or(url)
        .split('?')
        .next()
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_string()
}

// ---------------------------------------------------------------------------
// 1. RedditSourceProvider (`scraper` crate parsing old.reddit.com)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RedditSourceProvider {
    pub listing_url: String,
    pub timeout_seconds: u64,
}

impl Default for RedditSourceProvider {
    fn default() -> Self {
        Self {
            listing_url: NO_SLEEP_TOP_URL.to_string(),
            timeout_seconds: 30,
        }
    }
}

impl RedditSourceProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn absolute_url(url: &str) -> String {
        if url.starts_with("/r/") {
            format!("{OLD_REDDIT_BASE_URL}{url}")
        } else if url.starts_with(&format!("{OLD_REDDIT_BASE_URL}/")) {
            url.to_string()
        } else {
            String::new()
        }
    }

    /// Parse `(title, absolute_url)` pairs from an `old.reddit.com` listing HTML page.
    pub fn parse_listing_posts(html: &str) -> Vec<(String, String)> {
        let doc = Html::parse_document(html);
        let Ok(thing_sel) = Selector::parse("div.thing") else {
            return Vec::new();
        };
        let Ok(link_sel) = Selector::parse("a.title") else {
            return Vec::new();
        };
        let mut posts = Vec::new();
        for post in doc.select(&thing_sel) {
            let Some(link) = post.select(&link_sel).next() else {
                continue;
            };
            let href = link.value().attr("href").unwrap_or("");
            let abs = Self::absolute_url(href);
            if abs.is_empty() {
                continue;
            }
            let title = link
                .text()
                .collect::<Vec<_>>()
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            posts.push((title, abs));
        }
        posts
    }

    /// Extract story body paragraphs from an `old.reddit.com` post HTML page.
    pub fn extract_story_text(html: &str) -> String {
        let doc = Html::parse_document(html);
        let Ok(sel) = Selector::parse("div.entry.unvoted div.usertext-body div.md") else {
            return String::new();
        };
        let Some(node) = doc.select(&sel).next() else {
            return String::new();
        };
        node.text()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn read_html(&self, url: &str) -> ProviderResult<String> {
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), REDDIT_USER_AGENT.to_string());
        let bytes = http_get(url, &headers, self.timeout_seconds as f64, "reddit").await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Scrape a single Reddit post URL directly into a [`SourceStory`].
    pub async fn scrape_post(&self, url: &str) -> ProviderResult<SourceStory> {
        let html = self.read_html(url).await?;
        let text = Self::extract_story_text(&html);
        if text.trim().is_empty() {
            return Err(ProviderError::unavailable(
                "reddit",
                format!("No extractable story text found at {url}"),
            ));
        }
        let doc = Html::parse_document(&html);
        let title = Selector::parse("a.title")
            .ok()
            .and_then(|sel| doc.select(&sel).next())
            .map(|n| {
                n.text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|t| !t.is_empty())
            .or_else(|| {
                Selector::parse("title")
                    .ok()
                    .and_then(|sel| doc.select(&sel).next())
                    .map(|n| n.text().collect::<String>().trim().to_string())
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| "Queued Story".to_string());
        Ok(SourceStory {
            title,
            url: canonical_reddit_post_url(url),
            text,
        })
    }
}

#[async_trait]
impl SourceProvider for RedditSourceProvider {
    fn name(&self) -> &str {
        "reddit"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        let listing_html = self.read_html(&self.listing_url).await?;
        for (title, url) in Self::parse_listing_posts(&listing_html) {
            if existing_urls.contains(&url) {
                continue;
            }
            let Ok(story_html) = self.read_html(&url).await else {
                continue;
            };
            let text = Self::extract_story_text(&story_html);
            if !text.is_empty() {
                return Ok(SourceStory { title, url, text });
            }
        }
        Err(ProviderError::unavailable(
            "reddit",
            "No uncrawled r/nosleep story with extractable text was found",
        ))
    }
}

// ---------------------------------------------------------------------------
// 2. FirecrawlSourceProvider (Arctic Shift API + Firecrawl v2 /search & /scrape)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct FirecrawlSourceProvider {
    pub api_key: String,
    pub firecrawl_base: String,
    pub arctic_shift_url: String,
}

impl std::fmt::Debug for FirecrawlSourceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirecrawlSourceProvider")
            .field("configured", &!self.api_key.is_empty())
            .field("firecrawl_base", &self.firecrawl_base)
            .finish()
    }
}

impl Default for FirecrawlSourceProvider {
    fn default() -> Self {
        Self::from_environment()
    }
}

impl FirecrawlSourceProvider {
    pub fn from_environment() -> Self {
        Self {
            api_key: std::env::var("FIRECRAWL_API_KEY")
                .unwrap_or_default()
                .trim()
                .to_string(),
            firecrawl_base: FIRECRAWL_BASE.to_string(),
            arctic_shift_url: ARCTIC_SHIFT_POSTS_URL.to_string(),
        }
    }

    pub fn available(&self) -> bool {
        !self.api_key.is_empty()
    }

    async fn post_firecrawl(&self, path: &str, body: &JsonValue) -> ProviderResult<JsonValue> {
        if self.api_key.is_empty() {
            return Err(ProviderError::config(
                "firecrawl",
                "FIRECRAWL_API_KEY not set",
            ));
        }
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", self.api_key),
        );
        let url = format!("{}{path}", self.firecrawl_base.trim_end_matches('/'));
        http_post_json_value(&url, body, &headers, 60.0, "firecrawl").await
    }

    async fn scrape_post(&self, url: &str) -> ProviderResult<String> {
        let res = self
            .post_firecrawl("/scrape", &json!({"url": url, "formats": ["markdown"]}))
            .await?;
        Ok(res
            .get("data")
            .and_then(|d| d.get("markdown"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string())
    }

    /// Scrape a single URL via Firecrawl `/scrape` into a [`SourceStory`].
    pub async fn scrape_url(&self, url: &str) -> ProviderResult<SourceStory> {
        let res = self
            .post_firecrawl("/scrape", &json!({"url": url, "formats": ["markdown"]}))
            .await?;
        let markdown = res
            .get("data")
            .and_then(|d| d.get("markdown"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if markdown.is_empty() {
            return Err(ProviderError::unavailable(
                "firecrawl",
                format!("Firecrawl returned empty markdown for {url}"),
            ));
        }
        let title = res
            .get("data")
            .and_then(|d| d.get("metadata"))
            .and_then(|m| m.get("title"))
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("Queued Story")
            .to_string();
        Ok(SourceStory {
            title,
            url: canonical_reddit_post_url(url),
            text: markdown,
        })
    }

    fn extract_search_posts(result: &JsonValue) -> Vec<JsonValue> {
        match result.get("data") {
            Some(JsonValue::Object(map)) => map
                .get("web")
                .and_then(JsonValue::as_array)
                .cloned()
                .unwrap_or_default(),
            Some(JsonValue::Array(arr)) => arr.clone(),
            _ => Vec::new(),
        }
    }

    async fn fetch_nosleep_page(
        &self,
        limit: usize,
        before: Option<i64>,
    ) -> ProviderResult<Vec<JsonValue>> {
        let clamped = limit.clamp(1, 100);
        let mut url = format!(
            "{}?subreddit=nosleep&limit={clamped}&sort=desc",
            self.arctic_shift_url
        );
        if let Some(b) = before {
            url.push_str(&format!("&before={b}"));
        }
        let mut headers = BTreeMap::new();
        headers.insert(
            "User-Agent".to_string(),
            "nightmare-studio/1.0 (+r/nosleep-discovery)".to_string(),
        );
        let bytes = http_get(&url, &headers, 30.0, "arctic_shift").await?;
        let payload: JsonValue = serde_json::from_slice(&bytes).map_err(|e| {
            ProviderError::bad_output("arctic_shift", format!("Invalid Arctic Shift JSON: {e}"))
        })?;
        Ok(payload
            .get("data")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Discover up to `count` standalone uncrawled r/nosleep stories ranked by score via Arctic Shift.
    pub async fn discover_nosleep_batch(
        &self,
        existing_urls: &HashSet<String>,
        count: usize,
        min_words: usize,
        max_words: usize,
        min_score: i64,
        max_pages: usize,
    ) -> ProviderResult<Vec<SourceStory>> {
        let mut seen: HashSet<String> = existing_urls
            .iter()
            .filter(|u| !u.is_empty())
            .map(|u| canonical_url_simple(u))
            .collect();
        let mut candidates: Vec<(i64, SourceStory)> = Vec::new();
        let mut before: Option<i64> = None;

        for _ in 0..max_pages.max(1) {
            let rows = self.fetch_nosleep_page(100, before).await?;
            if rows.is_empty() {
                break;
            }
            let mut oldest_utc: Option<i64> = None;
            for row in rows {
                if let Some(created) = row.get("created_utc").and_then(JsonValue::as_f64) {
                    let c = created as i64;
                    oldest_utc = Some(oldest_utc.map_or(c, |prev| prev.min(c)));
                }
                let permalink = row
                    .get("permalink")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                if !permalink.contains("/r/nosleep/comments/") {
                    continue;
                }
                let url = if permalink.starts_with('/') {
                    format!("https://www.reddit.com{permalink}")
                } else {
                    permalink.to_string()
                };
                let canonical = canonical_url_simple(&url);
                if seen.contains(&canonical) {
                    continue;
                }
                let title = decode_basic_html_entities(
                    row.get("title").and_then(JsonValue::as_str).unwrap_or(""),
                )
                .trim()
                .to_string();
                if title.is_empty() || !is_standalone_story(&title) {
                    continue;
                }
                let raw_body = row
                    .get("selftext")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                if raw_body.is_empty()
                    || raw_body.eq_ignore_ascii_case("[removed]")
                    || raw_body.eq_ignore_ascii_case("[deleted]")
                {
                    continue;
                }
                let text = clean_nosleep_text(raw_body);
                let words = text.split_whitespace().count();
                if words < min_words || words > max_words {
                    continue;
                }
                let score = row.get("score").and_then(JsonValue::as_i64).unwrap_or(0);
                if score < min_score {
                    continue;
                }
                seen.insert(canonical);
                candidates.push((score, SourceStory { title, url, text }));
            }
            if candidates.len() >= count * 2 || oldest_utc.is_none() || oldest_utc == before {
                break;
            }
            before = oldest_utc;
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(candidates.into_iter().take(count).map(|(_, s)| s).collect())
    }

    /// Discover up to `count` stories (Arctic Shift r/nosleep first, Firecrawl v2 search fallback).
    pub async fn discover_batch(
        &self,
        existing_urls: &HashSet<String>,
        count: usize,
        min_chars: usize,
    ) -> ProviderResult<Vec<SourceStory>> {
        let mut seen: HashSet<String> = existing_urls
            .iter()
            .filter(|u| !u.is_empty())
            .map(|u| canonical_url_simple(u))
            .collect();
        let mut found = Vec::new();

        if let Ok(nosleep) = self
            .discover_nosleep_batch(existing_urls, count, 1000, 6000, 10, 5)
            .await
        {
            for story in nosleep {
                seen.insert(canonical_url_simple(&story.url));
                found.push(story);
            }
        }
        if found.len() >= count {
            found.truncate(count);
            return Ok(found);
        }

        for query in DISCOVERY_QUERIES {
            if found.len() >= count {
                break;
            }
            let result = self
                .post_firecrawl(
                    "/search",
                    &json!({
                        "query": query,
                        "limit": 15,
                        "scrapeOptions": {"formats": ["markdown"]},
                    }),
                )
                .await?;
            for post in Self::extract_search_posts(&result) {
                if found.len() >= count {
                    break;
                }
                let url = post
                    .get("url")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let canonical = canonical_url_simple(&url);
                if url.is_empty() || seen.contains(&canonical) || !is_valid_story_url(&url) {
                    continue;
                }
                let raw_title = post
                    .get("title")
                    .or_else(|| post.get("metadata").and_then(|m| m.get("title")))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                let title = raw_title
                    .replace(" - Creepypasta", "")
                    .replace(" | Creepypasta", "")
                    .replace(" : nosleep", "")
                    .replace(" - Reddit", "")
                    .trim()
                    .to_string();
                if title.is_empty() || !is_standalone_story(&title) {
                    continue;
                }
                let mut md = post
                    .get("markdown")
                    .or_else(|| post.get("content"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                if md.is_empty() {
                    let Ok(scraped) = self.scrape_post(&url).await else {
                        continue;
                    };
                    md = scraped;
                }
                let text = clean_story_markdown(&md);
                if text.chars().count() < min_chars {
                    continue;
                }
                seen.insert(canonical);
                found.push(SourceStory { title, url, text });
            }
        }
        Ok(found)
    }
}

#[async_trait]
impl SourceProvider for FirecrawlSourceProvider {
    fn name(&self) -> &str {
        "firecrawl"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        let result = self
            .post_firecrawl(
                "/search",
                &json!({
                    "query": "site:reddit.com/r/nosleep horror story",
                    "limit": 20,
                    "scrapeOptions": {"formats": ["markdown"]},
                }),
            )
            .await?;
        for post in Self::extract_search_posts(&result) {
            let url = post
                .get("url")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if url.is_empty() || existing_urls.contains(&url) {
                continue;
            }
            if !url.contains("/r/nosleep/comments/") && !url.contains("creepypasta.com/") {
                continue;
            }
            let title = post
                .get("title")
                .or_else(|| post.get("metadata").and_then(|m| m.get("title")))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let mut md = post
                .get("markdown")
                .or_else(|| post.get("content"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            if md.is_empty() {
                let Ok(scraped) = self.scrape_post(&url).await else {
                    continue;
                };
                md = scraped;
            }
            let text = clean_story_markdown(&md);
            if text.chars().count() > 500 {
                return Ok(SourceStory { title, url, text });
            }
        }
        Err(ProviderError::unavailable(
            "firecrawl",
            "No uncrawled r/nosleep story found via Firecrawl",
        ))
    }
}

// ---------------------------------------------------------------------------
// 3. EgoBrowserSourceProvider (from feat/mode-c-start-button / app/ego_browser_discovery.py)
// ---------------------------------------------------------------------------

/// Captured stdout/stderr/exit status of one `ego-browser nodejs` execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgoRunResult {
    pub returncode: i32,
    pub stdout: String,
    pub stderr: String,
}

const EGO_SCRIPT_TEMPLATE: &str = r##"
const CONFIG = __CONFIG__;

const encode = (value) => Buffer.from(JSON.stringify(value), "utf8").toString("base64");
const emitStory = (value) => console.log("NIGHTMARE_EGO_STORY=" + encode(value));
const emitError = (message) => console.log("NIGHTMARE_EGO_ERROR=" + encode(String(message)));

const profileKey = (value) => String(value || "").trim().toLowerCase();
const canonicalPostUrl = (raw) => {
  try {
    const url = new URL(raw);
    const match = url.pathname.match(/\/r\/nosleep\/comments\/([a-z0-9]+)/i);
    if (match) return "https://www.reddit.com/r/nosleep/comments/" + match[1].toLowerCase();
    return (url.origin + url.pathname).replace(/\/+$/, "").toLowerCase();
  } catch (_) {
    return String(raw || "").split("#")[0].split("?")[0].replace(/\/+$/, "").toLowerCase();
  }
};
const normalizePostUrl = (raw) => {
  try {
    const url = new URL(raw);
    if (!/\/r\/nosleep\/comments\/[a-z0-9]+/i.test(url.pathname)) return "";
    return ("https://www.reddit.com" + url.pathname).replace(/\/+$/, "") + "/";
  } catch (_) {
    return "";
  }
};
const sequelRe = new RegExp(CONFIG.sequelPattern, "i");
const isStandalone = (title) => {
  if (sequelRe.test(title)) return false;
  const low = String(title || "").toLowerCase();
  return !CONFIG.skipTitleTokens.some((token) => low.includes(token));
};
const toScore = (value) => {
  const parsed = parseInt(String(value || "").replace(/[^0-9-]/g, ""), 10);
  return Number.isFinite(parsed) ? parsed : 0;
};

let task = null;
try {
  const available = await profiles();
  const wanted = profileKey(CONFIG.profile);
  const profile =
    available.find((item) => profileKey(item.name) === wanted) ||
    available.find((item) => profileKey(item.name).includes(wanted)) ||
    null;
  if (!profile) {
    emitError(
      "ego-browser profile not found: " + CONFIG.profile +
      " (available: " + available.map((item) => item.name).join(", ") + ")"
    );
  } else {
    const spaceName =
      "nightmare-story-" + Date.now() + "-" + Math.floor(Math.random() * 100000);
    task = await createTaskSpace(spaceName, { profileId: profile.id });
    const page = task.page("p1");
    await page.goto(CONFIG.listingUrl, { timeout: CONFIG.timeoutMs });

    const listing = await page.evaluate(() => {
      return [...document.querySelectorAll("div.thing")].map((el) => {
        const link = el.querySelector("a.title");
        const score = el.querySelector(".score.unvoted");
        return {
          title: link ? link.textContent.trim() : "",
          href: link ? link.href : "",
          stickied: el.classList.contains("stickied"),
          promoted: el.getAttribute("data-promoted") === "true",
          domain: el.getAttribute("data-domain") || "",
          score: score ? score.textContent.trim() : "",
        };
      });
    });

    const existing = new Set(CONFIG.existingUrls.map(canonicalPostUrl));
    const candidates = [];
    for (const row of listing) {
      if (!row.href || !row.title) continue;
      if (row.stickied || row.promoted) continue;
      if (row.domain && row.domain !== "self.nosleep") continue;
      if (existing.has(canonicalPostUrl(row.href))) continue;
      if (!isStandalone(row.title)) continue;
      if (toScore(row.score) < CONFIG.minScore) continue;
      candidates.push(row);
    }

    if (candidates.length === 0) {
      emitError("No uncrawled r/nosleep story found in the ego-browser listing");
    } else {
      let found = null;
      for (const candidate of candidates.slice(0, CONFIG.maxCandidates)) {
        await page.goto(candidate.href, { timeout: CONFIG.timeoutMs });
        const post = await page.evaluate(() => {
          const bodySelectors = [
            "div.entry.unvoted div.usertext-body div.md",
            "div.usertext-body div.md",
            "div[id$='-post-rtjson-content']",
            "shreddit-post [slot='text-body']",
            "div[data-click-id='text']",
          ];
          let body = "";
          for (const selector of bodySelectors) {
            const el = document.querySelector(selector);
            const text = el ? (el.innerText || el.textContent || "").trim() : "";
            if (text.length > body.length) body = text;
          }
          const heading = document.querySelector("a.title, h1[slot='title'], h1");
          return {
            title: heading ? heading.textContent.trim() : "",
            body,
          };
        });
        const title = (candidate.title || post.title || "").trim();
        const text = (post.body || "").trim();
        const words = text.split(/\s+/).filter(Boolean).length;
        if (!text || words < CONFIG.minWords || words > CONFIG.maxWords) continue;
        const url = normalizePostUrl(candidate.href) || candidate.href;
        found = { title, url, text, score: toScore(candidate.score) };
        break;
      }
      if (found) {
        emitStory(found);
      } else {
        emitError("No uncrawled r/nosleep story with extractable text was found via ego-browser");
      }
    }
  }
} catch (err) {
  emitError(err && err.message ? err.message : String(err));
} finally {
  if (task) {
    try {
      await task.finish({ keep: [] });
    } catch (_) {}
  }
}
"##;

/// Render the `ego-browser nodejs` script with config JSON baked in.
pub fn build_ego_discovery_script(config: &JsonValue) -> String {
    let encoded = serde_json::to_string(config).unwrap_or_else(|_| "{}".to_string());
    EGO_SCRIPT_TEMPLATE.replace("__CONFIG__", &encoded)
}

/// Parse `NIGHTMARE_EGO_STORY=<base64>` or `NIGHTMARE_EGO_ERROR=<base64>` from CLI output.
pub fn parse_ego_output(result: &EgoRunResult) -> ProviderResult<SourceStory> {
    let combined = format!("{}\n{}", result.stdout, result.stderr);
    if let Some(caps) = ego_marker_regex().captures(&combined) {
        let kind = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let encoded = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let decoded_bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .map_err(|e| {
                ProviderError::bad_output(
                    "ego_browser",
                    format!("ego-browser discovery returned an unreadable result: {e}"),
                )
            })?;
        let decoded = String::from_utf8(decoded_bytes).map_err(|e| {
            ProviderError::bad_output(
                "ego_browser",
                format!("ego-browser discovery returned non-UTF-8 result: {e}"),
            )
        })?;
        if kind == "ERROR" {
            let msg = decoded.trim();
            return Err(ProviderError::unavailable(
                "ego_browser",
                if msg.is_empty() {
                    "ego-browser discovery failed".to_string()
                } else {
                    msg.to_string()
                },
            ));
        }
        let payload: JsonValue = serde_json::from_str(&decoded).map_err(|e| {
            ProviderError::bad_output(
                "ego_browser",
                format!("ego-browser discovery returned invalid JSON: {e}"),
            )
        })?;
        let title = payload
            .get("title")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let url = payload
            .get("url")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let text = payload
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        if title.is_empty() || text.trim().is_empty() {
            return Err(ProviderError::bad_output(
                "ego_browser",
                "ego-browser discovery returned an empty title or story body",
            ));
        }
        if !is_standalone_story(&title) {
            return Err(ProviderError::bad_output(
                "ego_browser",
                format!("ego-browser discovery returned a non-standalone story: {title}"),
            ));
        }
        return Ok(SourceStory { title, url, text });
    }

    let tail = format!("{}\n{}", result.stderr, result.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .map(str::to_string)
        .unwrap_or_else(|| format!("exit code {}", result.returncode));
    Err(ProviderError::unavailable(
        "ego_browser",
        format!(
            "ego-browser discovery failed: {}",
            strip_url_credentials(&tail)
        ),
    ))
}

fn resolve_ego_browser_bin() -> ProviderResult<PathBuf> {
    if let Ok(found) = which::which("ego-browser") {
        return Ok(found);
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let known = PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("ego")
            .join("active_version_dir")
            .join("ego-browser.exe");
        if known.is_file() {
            return Ok(known);
        }
    }
    Err(ProviderError::unavailable(
        "ego_browser",
        "ego-browser CLI not found on PATH — install ego lite and run `ego-browser skill`",
    ))
}

async fn run_ego_browser_script(script: &str, timeout_s: f64) -> ProviderResult<EgoRunResult> {
    let exe = resolve_ego_browser_bin()?;
    let mut cmd = Command::new(exe);
    cmd.arg("nodejs")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        ProviderError::unavailable(
            "ego_browser",
            format!("ego-browser discovery could not start: {e}"),
        )
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes()).await;
        drop(stdin);
    }
    let output = tokio::time::timeout(
        Duration::from_secs_f64(timeout_s.max(5.0)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| {
        ProviderError::unavailable(
            "ego_browser",
            format!("ego-browser discovery timed out after {timeout_s:.0}s"),
        )
    })?
    .map_err(|e| {
        ProviderError::unavailable(
            "ego_browser",
            format!("ego-browser discovery failed waiting: {e}"),
        )
    })?;
    Ok(EgoRunResult {
        returncode: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

type EgoRunnerFn = Arc<
    dyn Fn(String, f64) -> futures::future::BoxFuture<'static, ProviderResult<EgoRunResult>>
        + Send
        + Sync,
>;

/// Story discovery through `ego-browser nodejs` using the operator's real Chrome profile.
#[derive(Clone)]
pub struct EgoBrowserSourceProvider {
    pub profile: String,
    pub listing_url: String,
    pub min_words: usize,
    pub max_words: usize,
    pub min_score: i64,
    pub max_candidates: usize,
    pub timeout_seconds: u64,
    pub page_timeout_seconds: u64,
    runner: Option<EgoRunnerFn>,
}

impl std::fmt::Debug for EgoBrowserSourceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgoBrowserSourceProvider")
            .field("profile", &self.profile)
            .field("listing_url", &self.listing_url)
            .finish()
    }
}

impl Default for EgoBrowserSourceProvider {
    fn default() -> Self {
        let profile = std::env::var("NIGHTMARE_EGO_PROFILE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_EGO_PROFILE.to_string());
        Self {
            profile,
            listing_url: DEFAULT_EGO_LISTING_URL.to_string(),
            min_words: 1000,
            max_words: 6000,
            min_score: 10,
            max_candidates: 6,
            timeout_seconds: 120,
            page_timeout_seconds: 60,
            runner: None,
        }
    }
}

impl EgoBrowserSourceProvider {
    pub fn with_runner<F, Fut>(mut self, runner: F) -> Self
    where
        F: Fn(String, f64) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ProviderResult<EgoRunResult>> + Send + 'static,
    {
        self.runner = Some(Arc::new(move |script, timeout| {
            Box::pin(runner(script, timeout))
        }));
        self
    }

    pub fn config_json(&self, existing_urls: &HashSet<String>) -> JsonValue {
        let mut canonical_existing: Vec<String> = existing_urls
            .iter()
            .filter(|u| !u.is_empty())
            .map(|u| canonical_reddit_post_url(u))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        canonical_existing.sort();
        json!({
            "profile": self.profile,
            "listingUrl": self.listing_url,
            "existingUrls": canonical_existing,
            "sequelPattern": r"(?:\b(?:part|pt\.?)\s*(?:[2-9]|\d{2,}|ii|iii|iv|v|vi|final)\b|\bfinal\s+part\b|\[?\bupdate\b\]?:?|\booc\b)",
            "skipTitleTokens": SKIP_TITLE_TOKENS,
            "minWords": self.min_words,
            "maxWords": self.max_words,
            "minScore": self.min_score,
            "maxCandidates": self.max_candidates,
            "timeoutMs": self.page_timeout_seconds * 1000,
        })
    }
}

#[async_trait]
impl SourceProvider for EgoBrowserSourceProvider {
    fn name(&self) -> &str {
        "ego_browser"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        let script = build_ego_discovery_script(&self.config_json(existing_urls));
        let result = if let Some(runner) = &self.runner {
            runner(script, self.timeout_seconds as f64).await?
        } else {
            run_ego_browser_script(&script, self.timeout_seconds as f64).await?
        };
        parse_ego_output(&result)
    }
}

// ---------------------------------------------------------------------------
// 4. FallbackSourceProvider
// ---------------------------------------------------------------------------

/// Tries story providers in declaration order until one returns a story.
#[derive(Clone, Default)]
pub struct FallbackSourceProvider {
    providers: Vec<Arc<dyn SourceProvider>>,
}

impl FallbackSourceProvider {
    pub fn new(providers: Vec<Arc<dyn SourceProvider>>) -> Self {
        Self { providers }
    }
}

#[async_trait]
impl SourceProvider for FallbackSourceProvider {
    fn name(&self) -> &str {
        "fallback"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        if self.providers.is_empty() {
            return Err(ProviderError::config(
                "discovery",
                "no discovery providers configured",
            ));
        }
        let mut errors = Vec::new();
        for provider in &self.providers {
            match provider.discover(existing_urls).await {
                Ok(story) => return Ok(story),
                Err(err) => {
                    errors.push(format!("{}: {}", provider.name(), err));
                }
            }
        }
        Err(ProviderError::unavailable(
            "discovery",
            format!(
                "All story discovery providers failed: {}",
                errors.join(" | ")
            ),
        ))
    }
}

// ---------------------------------------------------------------------------
// 5. LocalFileSourceProvider (`data/scraped_reddit_story.json`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LocalFileSourceProvider {
    pub path: PathBuf,
}

impl Default for LocalFileSourceProvider {
    fn default() -> Self {
        Self {
            path: PathBuf::from("data/scraped_reddit_story.json"),
        }
    }
}

impl LocalFileSourceProvider {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

#[async_trait]
impl SourceProvider for LocalFileSourceProvider {
    fn name(&self) -> &str {
        "local_file"
    }

    async fn discover(&self, existing_urls: &HashSet<String>) -> ProviderResult<SourceStory> {
        if !self.path.is_file() {
            return Err(ProviderError::unavailable(
                "local_file",
                format!("Local story file not found: {}", self.path.display()),
            ));
        }
        let raw = std::fs::read_to_string(&self.path)?;
        let parsed: JsonValue = serde_json::from_str(&raw).map_err(|e| {
            ProviderError::bad_output(
                "local_file",
                format!("Invalid JSON in {}: {e}", self.path.display()),
            )
        })?;
        let candidates = match parsed {
            JsonValue::Array(arr) => arr,
            obj @ JsonValue::Object(_) => vec![obj],
            _ => Vec::new(),
        };
        let canonical_existing: HashSet<String> = existing_urls
            .iter()
            .map(|u| canonical_reddit_post_url(u))
            .collect();
        for item in candidates {
            let title = item
                .get("title")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let url = item
                .get("url")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let text = item
                .get("text")
                .or_else(|| item.get("body"))
                .or_else(|| item.get("selftext"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() || text.is_empty() {
                continue;
            }
            if !url.is_empty() && canonical_existing.contains(&canonical_reddit_post_url(&url)) {
                continue;
            }
            return Ok(SourceStory { title, url, text });
        }
        Err(ProviderError::unavailable(
            "local_file",
            format!("No uncrawled story found in {}", self.path.display()),
        ))
    }
}

/// Default discovery chain: EgoBrowser -> Firecrawl (if key set) -> Reddit -> LocalFile.
pub fn default_source_provider() -> FallbackSourceProvider {
    let mut providers: Vec<Arc<dyn SourceProvider>> =
        vec![Arc::new(EgoBrowserSourceProvider::default())];
    let firecrawl = FirecrawlSourceProvider::from_environment();
    if firecrawl.available() {
        providers.push(Arc::new(firecrawl));
    }
    providers.push(Arc::new(RedditSourceProvider::new()));
    providers.push(Arc::new(LocalFileSourceProvider::default()));
    FallbackSourceProvider::new(providers)
}
