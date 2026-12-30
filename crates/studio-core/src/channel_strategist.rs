//! Pure, immutable autonomous channel & niche strategist (D-96: structural metrics only,
//! zero hardcoded story-content keywords).
//!
//! Analyzes the channel's own YouTube checkpoints + upload cadence alongside competitor outlier
//! titles from `youtube_seo_evidence.json` and emits deduplicatable `channel_learnings` items.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

fn f64_field(obj: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        let Some(v) = obj.get(*k) else { continue };
        if let Some(n) = v.as_f64().filter(|x| x.is_finite()) {
            return Some(n);
        }
        if let Some(s) = v.as_str() {
            if let Ok(n) = s.trim().parse::<f64>() {
                if n.is_finite() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn str_field<'a>(obj: &'a Value, keys: &[&str]) -> &'a str {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    ""
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

fn parse_rfc3339(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn is_warning_condition_title(title: &str) -> bool {
    let low = title.to_ascii_lowercase();
    let starts_if = low.starts_with("if ") || low.contains(" if ");
    let imperative = ["don't ", "dont ", "never ", "let him ", "let her ", "run ", "hide ", "stop "]
        .iter()
        .any(|tok| low.contains(tok));
    starts_if && imperative
}

fn is_compilation_title(title: &str) -> bool {
    let low = title.to_ascii_lowercase();
    let has_number = low
        .split_whitespace()
        .any(|w| w.trim_matches(|c: char| !c.is_ascii_digit()).parse::<u32>().is_ok_and(|n| n >= 2));
    let has_plural_stories = low.contains("stories")
        || low.contains("compilation")
        || low.contains("anthology")
        || low.contains("bingeable");
    has_number && has_plural_stories
}

fn has_generic_suffix(title: &str) -> bool {
    let low = title.to_ascii_lowercase();
    low.contains("| reddit horror story")
        || low.contains("(full story)")
        || low.contains("scary stories | nosleep")
}

/// Analyze channel checkpoints, episode upload cadence, and competitor SEO evidence into
/// actionable, structured strategy insights without any hardcoded story topic keywords.
pub fn analyze_channel_and_niche(
    checkpoints: &[Value],
    episodes: &[Value],
    seo_evidence: &Value,
    thresholds: &Value,
) -> Value {
    let min_ctr = f64_field(thresholds, &["min_ctr_pct"]).unwrap_or(4.0);
    let min_avp = f64_field(thresholds, &["min_avg_view_pct"]).unwrap_or(35.0);

    // Keep the latest checkpoint per video_id (fallback to episode_id).
    let mut latest_by_video: HashMap<String, &Value> = HashMap::new();
    for cp in checkpoints {
        let vid = str_field(cp, &["video_id"]);
        let eid = str_field(cp, &["episode_id"]);
        let key = if !vid.is_empty() {
            vid.to_string()
        } else if !eid.is_empty() {
            eid.to_string()
        } else {
            continue;
        };
        let cur_h = f64_field(cp, &["checkpoint_hours"]).unwrap_or(0.0);
        let replace = match latest_by_video.get(&key) {
            None => true,
            Some(prev) => cur_h >= f64_field(prev, &["checkpoint_hours"]).unwrap_or(0.0),
        };
        if replace {
            latest_by_video.insert(key, cp);
        }
    }

    let mut total_views = 0.0f64;
    let mut total_impressions = 0.0f64;
    let mut weighted_ctr_num = 0.0f64;
    let mut weighted_avd_num = 0.0f64;
    let mut weighted_avp_num = 0.0f64;
    let mut avd_weight = 0.0f64;
    let mut avp_weight = 0.0f64;
    let mut browse_impressions = 0.0f64;
    let mut search_impressions = 0.0f64;
    let mut suggested_impressions = 0.0f64;

    let mut top_views: Option<(f64, String, String)> = None;
    let mut top_avd: Option<(f64, String, String)> = None;
    let mut generic_suffix_count = 0usize;

    let mut ep_titles: HashMap<String, String> = HashMap::new();
    for ep in episodes {
        let id = str_field(ep, &["id"]);
        let title = str_field(ep, &["title"]);
        if !id.is_empty() && !title.is_empty() {
            ep_titles.insert(id.to_string(), title.to_string());
        }
    }

    for (vid, cp) in &latest_by_video {
        let metrics = cp.get("metrics").filter(|v| v.is_object()).unwrap_or(cp);
        let views = f64_field(metrics, &["views"]).unwrap_or(0.0).max(0.0);
        let impressions = f64_field(metrics, &["impressions"]).unwrap_or(0.0).max(0.0);
        let ctr = f64_field(metrics, &["ctr_pct", "ctr"]);
        let avd = f64_field(metrics, &["avg_view_duration_seconds", "avd_seconds"]);
        let avp = f64_field(metrics, &["avg_view_pct", "avp_pct"]);
        let eid = str_field(cp, &["episode_id"]);
        let title = {
            let mt = str_field(metrics, &["title"]);
            if !mt.is_empty() {
                mt.to_string()
            } else {
                ep_titles.get(eid).cloned().unwrap_or_default()
            }
        };
        if has_generic_suffix(&title) {
            generic_suffix_count += 1;
        }

        total_views += views;
        total_impressions += impressions;
        if let Some(c) = ctr {
            weighted_ctr_num += c * impressions.max(1.0);
        }
        if let Some(d) = avd {
            let w = views.max(1.0);
            weighted_avd_num += d * w;
            avd_weight += w;
            if top_avd.as_ref().map(|t| d > t.0).unwrap_or(true) {
                top_avd = Some((d, vid.clone(), title.clone()));
            }
        }
        if let Some(p) = avp {
            let w = views.max(1.0);
            weighted_avp_num += p * w;
            avp_weight += w;
        }
        browse_impressions += f64_field(metrics, &["browse_impressions"]).unwrap_or(0.0);
        search_impressions += f64_field(metrics, &["search_impressions"]).unwrap_or(0.0);
        suggested_impressions += f64_field(metrics, &["suggested_impressions"]).unwrap_or(0.0);

        if views > 0.0 && top_views.as_ref().map(|t| views > t.0).unwrap_or(true) {
            top_views = Some((views, vid.clone(), title));
        }
    }

    let video_count = latest_by_video.len();
    let avg_ctr = if total_impressions > 0.0 {
        weighted_ctr_num / total_impressions
    } else {
        0.0
    };
    let avg_avd_seconds = if avd_weight > 0.0 {
        weighted_avd_num / avd_weight
    } else {
        0.0
    };
    let avg_avp_pct = if avp_weight > 0.0 {
        weighted_avp_num / avp_weight
    } else {
        0.0
    };

    // Detect upload burst: >= 4 uploads within any rolling 5-day window.
    let mut upload_times: Vec<DateTime<Utc>> = episodes
        .iter()
        .filter_map(|ep| {
            let raw = str_field(ep, &["published_at", "scheduled_for", "created_at"]);
            parse_rfc3339(raw)
        })
        .collect();
    upload_times.sort();
    let mut max_uploads_5d = 0usize;
    for (i, start_dt) in upload_times.iter().enumerate() {
        let count = upload_times[i..]
            .iter()
            .take_while(|dt| (**dt - *start_dt).num_hours() <= 120)
            .count();
        max_uploads_5d = max_uploads_5d.max(count);
    }

    // Mine competitor outliers from youtube_seo_evidence.json (handles both `channels[].top_5_videos`
    // and `top_search_videos_with_tags` / `top_videos`).
    let mut outlier_rows: Vec<Value> = Vec::new();
    let mut warning_outliers = 0usize;
    let mut compilation_outliers = 0usize;
    let mut pattern_samples: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();

    if let Some(channels) = seo_evidence.get("channels").and_then(Value::as_array) {
        for ch in channels {
            let ch_name = str_field(ch, &["channel", "handle"]);
            let videos = ch
                .get("top_5_videos")
                .or_else(|| ch.get("videos"))
                .and_then(Value::as_array);
            let Some(videos) = videos else { continue };
            let mut view_vals: Vec<f64> = videos
                .iter()
                .filter_map(|v| f64_field(v, &["views"]))
                .filter(|&x| x > 0.0)
                .collect();
            let med = median(&mut view_vals).max(1.0);
            for v in videos {
                let views = f64_field(v, &["views"]).unwrap_or(0.0);
                let title = str_field(v, &["title"]);
                if title.is_empty() || views <= 0.0 {
                    continue;
                }
                let ratio = (views / med * 10.0).round() / 10.0;
                let is_outlier = ratio >= 1.5 || videos.len() <= 5;
                if is_outlier {
                    if is_warning_condition_title(title) {
                        warning_outliers += 1;
                        pattern_samples
                            .entry("warning_condition")
                            .or_default()
                            .push(title.to_string());
                    }
                    if is_compilation_title(title) {
                        compilation_outliers += 1;
                        pattern_samples
                            .entry("compilation")
                            .or_default()
                            .push(title.to_string());
                    }
                    outlier_rows.push(json!({
                        "channel": ch_name,
                        "id": str_field(v, &["id"]),
                        "title": title,
                        "views": views as u64,
                        "outlier_ratio": ratio,
                    }));
                }
            }
        }
    }
    for list_key in ["top_search_videos_with_tags", "top_videos"] {
        if let Some(items) = seo_evidence.get(list_key).and_then(Value::as_array) {
            for v in items {
                let title = str_field(v, &["title"]);
                let views = f64_field(v, &["views"]).unwrap_or(0.0);
                if title.is_empty() {
                    continue;
                }
                if is_warning_condition_title(title) {
                    warning_outliers += 1;
                    pattern_samples
                        .entry("warning_condition")
                        .or_default()
                        .push(title.to_string());
                }
                if is_compilation_title(title) {
                    compilation_outliers += 1;
                    pattern_samples
                        .entry("compilation")
                        .or_default()
                        .push(title.to_string());
                }
                outlier_rows.push(json!({
                    "channel": str_field(v, &["channel"]),
                    "id": str_field(v, &["id"]),
                    "title": title,
                    "views": views as u64,
                    "outlier_ratio": Value::Null,
                }));
            }
        }
    }

    outlier_rows.sort_by_key(|r| std::cmp::Reverse(r.get("views").and_then(Value::as_u64).unwrap_or(0)));
    outlier_rows.truncate(15);

    let mut generated_learnings: Vec<Value> = Vec::new();
    if video_count > 0 && total_impressions >= 20.0 && avg_ctr < min_ctr {
        let suffix_note = if generic_suffix_count > 0 {
            format!(" Phát hiện {generic_suffix_count} video dùng hậu tố chung chung (cần loại bỏ).")
        } else {
            String::new()
        };
        generated_learnings.push(json!({
            "category": "packaging",
            "lesson": format!(
                "Phân tích tự động: CTR trung bình {avg_ctr:.2}% < ngưỡng {min_ctr:.1}% trên {total_impressions:.0} lượt hiển thị ({video_count} video). Rút gọn tiêu đề <=78 ký tự và nêu thẳng tình huống bất thường cụ thể.{suffix_note}"
            ),
            "evidence": {
                "source": "autonomous_self_analyzer",
                "avg_ctr_pct": (avg_ctr * 100.0).round() / 100.0,
                "impressions": total_impressions as u64,
                "views": total_views as u64,
                "browse_impressions": browse_impressions as u64,
                "search_impressions": search_impressions as u64,
                "suggested_impressions": suggested_impressions as u64,
            }
        }));
    }

    if video_count > 0 && avp_weight > 0.0 && avg_avp_pct < min_avp {
        generated_learnings.push(json!({
            "category": "retention",
            "lesson": format!(
                "Phân tích tự động: Tỷ lệ xem trung bình {avg_avp_pct:.2}% (AVD ~{avg_avd_seconds:.0}s) thấp hơn ngưỡng {min_avp:.1}%. Rút gọn cold open <=5s và đẩy điểm gãy lên trong 45s đầu."
            ),
            "evidence": {
                "source": "autonomous_self_analyzer",
                "avg_view_pct": (avg_avp_pct * 100.0).round() / 100.0,
                "avg_view_duration_seconds": avg_avd_seconds.round() as u64,
            }
        }));
    }

    if max_uploads_5d >= 4 && video_count > 0 && avg_ctr < min_ctr {
        generated_learnings.push(json!({
            "category": "cadence",
            "lesson": format!(
                "Phân tích tự động: Tần suất đăng dồn {max_uploads_5d} tập/5 ngày trong khi CTR={avg_ctr:.2}% < {min_ctr:.1}%. Nên giãn nhịp để chăm chút hook 45s đầu và Thumbnail A/B."
            ),
            "evidence": {
                "source": "autonomous_self_analyzer",
                "max_uploads_in_5d": max_uploads_5d,
                "avg_ctr_pct": (avg_ctr * 100.0).round() / 100.0,
            }
        }));
    }

    if let (Some((tv, tv_id, tv_title)), Some((ta, ta_id, ta_title))) = (&top_views, &top_avd) {
        generated_learnings.push(json!({
            "category": "content_strategy",
            "lesson": format!(
                "Phân tích tự động top hiệu quả kênh: cao views nhất '{tv_id}' ({tv:.0} views — {tv_title}); giữ chân lâu nhất '{ta_id}' ({ta:.0}s — {ta_title}). Ưu tiên nhân bản cấu trúc hook & pacing của 2 video này."
            ),
            "evidence": {
                "source": "autonomous_self_analyzer",
                "top_views_video_id": tv_id,
                "top_views": *tv as u64,
                "top_avd_video_id": ta_id,
                "top_avd_seconds": *ta as u64,
            }
        }));
    }

    if warning_outliers > 0 || compilation_outliers > 0 {
        generated_learnings.push(json!({
            "category": "packaging",
            "lesson": format!(
                "Phân tích tự động outlier ngách: phát hiện {warning_outliers} mẫu tiêu đề điều kiện cảnh báo ('If ... DON'T/NEVER') và {compilation_outliers} mẫu tuyển tập nhiều truyện (số lượng >=2). Ưu tiên cấu trúc này khi đóng gói Title A/B."
            ),
            "evidence": {
                "source": "autonomous_self_analyzer",
                "warning_condition_count": warning_outliers,
                "compilation_count": compilation_outliers,
                "samples": pattern_samples,
            }
        }));
    }

    json!({
        "analyzed_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "cohort_summary": {
            "videos_tracked": video_count,
            "total_views": total_views as u64,
            "total_impressions": total_impressions as u64,
            "avg_ctr_pct": (avg_ctr * 100.0).round() / 100.0,
            "avg_view_duration_seconds": avg_avd_seconds.round() as u64,
            "avg_view_pct": (avg_avp_pct * 100.0).round() / 100.0,
            "browse_impressions": browse_impressions as u64,
            "search_impressions": search_impressions as u64,
            "suggested_impressions": suggested_impressions as u64,
            "max_uploads_in_5d": max_uploads_5d,
            "generic_suffix_count": generic_suffix_count,
        },
        "top_performers": {
            "by_views": top_views.map(|(v, id, t)| json!({"video_id": id, "views": v as u64, "title": t})),
            "by_avd": top_avd.map(|(d, id, t)| json!({"video_id": id, "avg_view_duration_seconds": d.round() as u64, "title": t})),
        },
        "niche_outliers": {
            "count": outlier_rows.len(),
            "warning_condition_count": warning_outliers,
            "compilation_count": compilation_outliers,
            "top_videos": outlier_rows,
        },
        "generated_learnings": generated_learnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_cohort_ctr_retention_cadence_and_top_performers() {
        let checkpoints = vec![
            json!({
                "video_id": "v1",
                "episode_id": "e1",
                "checkpoint_hours": 24,
                "metrics": {
                    "title": "My Story | Reddit Horror Story",
                    "views": 208,
                    "impressions": 200,
                    "ctr_pct": 1.2,
                    "avg_view_duration_seconds": 42,
                    "avg_view_pct": 4.1,
                    "browse_impressions": 2,
                    "search_impressions": 158,
                }
            }),
            json!({
                "video_id": "v2",
                "episode_id": "e2",
                "checkpoint_hours": 48,
                "metrics": {
                    "title": "Field Shadow",
                    "views": 40,
                    "impressions": 50,
                    "ctr_pct": 1.2,
                    "avg_view_duration_seconds": 395,
                    "avg_view_pct": 25.0,
                }
            }),
        ];
        let episodes = vec![
            json!({"id": "e1", "created_at": "2026-12-20T09:00:00Z"}),
            json!({"id": "e2", "created_at": "2026-12-21T09:00:00Z"}),
            json!({"id": "e3", "created_at": "2026-12-22T09:00:00Z"}),
            json!({"id": "e4", "created_at": "2026-12-23T09:00:00Z"}),
            json!({"id": "e5", "created_at": "2026-12-24T09:00:00Z"}),
        ];
        let seo = json!({
            "channels": [{
                "channel": "Demo",
                "top_5_videos": [
                    {"id": "x1", "title": "If Your Phone Rings Twice... DON'T ANSWER", "views": 280000},
                    {"id": "x2", "title": "3 Terrifying True Home Alone Stories", "views": 300000},
                ]
            }]
        });
        let thresholds = json!({"min_ctr_pct": 4.0, "min_avg_view_pct": 35.0});

        let report = analyze_channel_and_niche(&checkpoints, &episodes, &seo, &thresholds);
        assert_eq!(report["cohort_summary"]["videos_tracked"], json!(2));
        assert_eq!(report["cohort_summary"]["max_uploads_in_5d"], json!(5));
        assert_eq!(report["cohort_summary"]["generic_suffix_count"], json!(1));
        assert_eq!(report["top_performers"]["by_views"]["video_id"], json!("v1"));
        assert_eq!(report["top_performers"]["by_avd"]["video_id"], json!("v2"));
        assert_eq!(report["niche_outliers"]["warning_condition_count"], json!(1));
        assert_eq!(report["niche_outliers"]["compilation_count"], json!(1));

        let cats: Vec<&str> = report["generated_learnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| l["category"].as_str())
            .collect();
        assert!(cats.contains(&"packaging"));
        assert!(cats.contains(&"retention"));
        assert!(cats.contains(&"cadence"));
        assert!(cats.contains(&"content_strategy"));
    }
}
