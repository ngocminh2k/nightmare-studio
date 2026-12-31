//! Shared status buckets + counts for Tổng quan and Tập (FIX-04, single definition).
//! `Producing` / `Review` / `Ready` / `Published` / `Failed`; anything else → `Other`.

use std::collections::HashMap;

use crate::components::ui::noir::status_display;
use crate::types::EpisodeBrief;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bucket {
    Producing,
    Review,
    Ready,
    Published,
    Failed,
    Other,
}

/// The single bucket definition for every episode status.
pub(crate) fn bucket_of(status: &str) -> Bucket {
    match status.trim() {
        "discovered" | "selected" | "queued" | "script_ready" | "rewritten" | "storyboarded"
        | "assets_ready" | "generating_assets" | "assets_approved" | "audio_ready"
        | "voice_ready" | "video_ready" | "running" => Bucket::Producing,
        "awaiting_final_review" | "awaiting_asset_review" | "awaiting_script_review"
        | "awaiting_images_review" => Bucket::Review,
        "final_approved" | "completed" | "scheduled" => Bucket::Ready,
        "published" => Bucket::Published,
        "failed" | "error" => Bucket::Failed,
        _ => Bucket::Other,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub producing: usize,
    pub review: usize,
    pub ready: usize,
    pub published: usize,
    pub failed: usize,
    pub other: usize,
    pub awaiting_final_review: usize,
    pub awaiting_asset_review: usize,
    pub awaiting_script_review: usize,
    by_status: HashMap<String, usize>,
}

impl Counts {
    fn add(&mut self, status: &str, n: usize) {
        if n == 0 {
            return;
        }
        let key = status.trim();
        match bucket_of(key) {
            Bucket::Producing => self.producing += n,
            Bucket::Review => self.review += n,
            Bucket::Ready => self.ready += n,
            Bucket::Published => self.published += n,
            Bucket::Failed => self.failed += n,
            Bucket::Other => self.other += n,
        }
        match key {
            "awaiting_final_review" => self.awaiting_final_review += n,
            "awaiting_asset_review" => self.awaiting_asset_review += n,
            "awaiting_script_review" => self.awaiting_script_review += n,
            _ => {}
        }
        if key != "awaiting_images_review" {
            *self.by_status.entry(key.to_string()).or_insert(0) += n;
        }
    }

    pub(crate) fn total(&self) -> usize {
        self.producing + self.review + self.ready + self.published + self.failed + self.other
    }

    pub(crate) fn count(&self, bucket: Bucket) -> usize {
        match bucket {
            Bucket::Producing => self.producing,
            Bucket::Review => self.review,
            Bucket::Ready => self.ready,
            Bucket::Published => self.published,
            Bucket::Failed => self.failed,
            Bucket::Other => self.other,
        }
    }

    /// Footer for the "Đang sản xuất" KPI: groups that sum exactly to `producing`.
    /// e.g. "3 mới nhận · 6 chờ ảnh · 1 ảnh xong · 4 audio xong".
    pub(crate) fn producing_breakdown(&self) -> String {
        const ORDER: [&str; 6] = [
            "Mới nhận",
            "Đã có lời",
            "Chờ ảnh",
            "Ảnh xong",
            "Audio xong",
            "Đang chạy",
        ];
        let mut groups: Vec<(String, usize)> = Vec::new();
        for (status, &n) in &self.by_status {
            if bucket_of(status) != Bucket::Producing {
                continue;
            }
            let label = status_display(status, "").0;
            match groups.iter_mut().find(|(l, _)| *l == label) {
                Some(g) => g.1 += n,
                None => groups.push((label, n)),
            }
        }
        groups.sort_by_key(|(l, _)| ORDER.iter().position(|o| *o == l.as_str()).unwrap_or(ORDER.len()));
        groups
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(l, n)| format!("{n} {}", lower_first(l)))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(crate) fn counts(episodes: &[EpisodeBrief]) -> Counts {
    let mut out = Counts::default();
    for ep in episodes {
        out.add(&ep.status, 1);
    }
    out
}

/// Same buckets from the dashboard's `status_counts` map.
pub(crate) fn counts_from_map(map: &HashMap<String, u64>) -> Counts {
    let mut out = Counts::default();
    for (status, &n) in map {
        out.add(status, n as usize);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_of_covers_every_status() {
        for s in [
            "discovered", "selected", "queued", "script_ready", "rewritten", "storyboarded",
            "assets_ready", "generating_assets", "assets_approved", "audio_ready", "voice_ready",
            "video_ready", "running",
        ] {
            assert_eq!(bucket_of(s), Bucket::Producing, "{s}");
        }
        for s in [
            "awaiting_final_review",
            "awaiting_asset_review",
            "awaiting_script_review",
            "awaiting_images_review",
        ] {
            assert_eq!(bucket_of(s), Bucket::Review, "{s}");
        }
        for s in ["final_approved", "completed", "scheduled"] {
            assert_eq!(bucket_of(s), Bucket::Ready, "{s}");
        }
        assert_eq!(bucket_of("published"), Bucket::Published);
        for s in ["failed", "error"] {
            assert_eq!(bucket_of(s), Bucket::Failed, "{s}");
        }
        for s in ["blocked", "weird", ""] {
            assert_eq!(bucket_of(s), Bucket::Other, "{s}");
        }
    }

    #[test]
    fn counts_and_breakdown_sum_to_headline() {
        let mut map = HashMap::new();
        for (k, v) in [
            ("discovered", 3u64),
            ("assets_ready", 6),
            ("assets_approved", 1),
            ("audio_ready", 4),
            ("awaiting_asset_review", 2),
            ("awaiting_final_review", 8),
            ("awaiting_script_review", 1),
            ("final_approved", 5),
            ("completed", 1),
            ("scheduled", 1),
            ("published", 2),
            ("failed", 1),
            ("error", 1),
        ] {
            map.insert(k.to_string(), v);
        }
        let c = counts_from_map(&map);
        assert_eq!(c.producing, 14);
        assert_eq!(c.review, 11);
        assert_eq!(c.ready, 7);
        assert_eq!(c.published, 2);
        assert_eq!(c.failed, 2);
        assert_eq!(c.total(), 36);
        assert_eq!(c.awaiting_final_review, 8);
        assert_eq!(c.awaiting_asset_review, 2);
        assert_eq!(c.awaiting_script_review, 1);

        let line = c.producing_breakdown();
        assert_eq!(line, "3 mới nhận · 6 chờ ảnh · 1 ảnh xong · 4 audio xong");
        let sum: usize = line
            .split(" · ")
            .map(|p| p.split(' ').next().and_then(|n| n.parse::<usize>().ok()).unwrap())
            .sum();
        assert_eq!(sum, c.producing);
    }

    #[test]
    fn counts_from_episodes_matches_map_version() {
        let eps: Vec<EpisodeBrief> = [
            ("a", "assets_ready"),
            ("b", "awaiting_final_review"),
            ("c", "final_approved"),
            ("d", "published"),
            ("e", "failed"),
            ("f", "weird"),
        ]
        .iter()
        .map(|(id, status)| EpisodeBrief {
            id: id.to_string(),
            status: status.to_string(),
            ..Default::default()
        })
        .collect();
        let c = counts(&eps);
        assert_eq!((c.producing, c.review, c.ready, c.published, c.failed, c.other), (1, 1, 1, 1, 1, 1));
        assert_eq!(c.total(), eps.len());
        assert_eq!(c.count(Bucket::Review), 1);
    }
}
