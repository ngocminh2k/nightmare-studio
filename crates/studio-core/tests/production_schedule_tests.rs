use chrono::{TimeZone, Utc};
use serde_json::json;
use studio_core::channel_manager::{
    is_schedule_due, local_date, next_run_at, parse_daily_cron, parse_schedule_timezone,
    production_schedules_from_policy, schedule_timezone_from_policy,
};

#[test]
fn cron_validation_accepts_daily_and_rejects_invalid() {
    assert_eq!(parse_daily_cron("0 9 * * *").unwrap(), (0, 9));
    assert_eq!(parse_daily_cron("  45   23 * * * ").unwrap(), (45, 23));
    assert!(parse_daily_cron("60 9 * * *").is_err());
    assert!(parse_daily_cron("0 24 * * *").is_err());
    assert!(parse_daily_cron("*/15 * * * *").is_err());
    assert!(parse_daily_cron("0 9 * * 1").is_err());
    assert!(parse_daily_cron("0 9 * *").is_err());
    assert!(parse_daily_cron("").is_err());
}

#[test]
fn config_fallback_uses_legacy_daily_publish_schedule_for_flow_only() {
    let legacy = json!({
        "daily_publish_schedule": {
            "enabled": true,
            "production_cron_local": "30 7 * * *",
            "timezone": "Asia/Ho_Chi_Minh"
        }
    });
    let entries = production_schedules_from_policy(&legacy);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].mode, "flow");
    assert!(entries[0].enabled);
    assert_eq!(entries[0].cron_local, "30 7 * * *");
    assert_eq!(entries[1].mode, "code");
    assert!(!entries[1].enabled);
    assert_eq!(entries[1].cron_local, "0 9 * * *");
    assert_eq!(entries[2].mode, "gemini");
    assert!(!entries[2].enabled);
    assert_eq!(schedule_timezone_from_policy(&legacy), "Asia/Ho_Chi_Minh");
}

#[test]
fn explicit_production_schedules_override_legacy() {
    let policy = json!({
        "daily_publish_schedule": { "enabled": true, "production_cron_local": "0 9 * * *" },
        "production_schedules": {
            "flow": { "enabled": false, "cron_local": "15 10 * * *" },
            "code": { "enabled": true, "cron_local": "0 8 * * *" },
            "gemini": { "enabled": false }
        }
    });
    let entries = production_schedules_from_policy(&policy);
    assert_eq!(entries[0].cron_local, "15 10 * * *");
    assert!(!entries[0].enabled);
    assert!(entries[1].enabled);
    assert_eq!(entries[1].cron_local, "0 8 * * *");
    assert!(!entries[2].enabled);
    assert_eq!(entries[2].cron_local, "0 9 * * *"); // default
    assert_eq!(schedule_timezone_from_policy(&policy), "Asia/Ho_Chi_Minh"); // default
}

#[test]
fn file_policy_loads_production_schedules() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../config/prompt/channel_manager.yaml");
    let policy = studio_core::channel_manager::load_channel_manager_policy(Some(&path)).unwrap();
    let entries = production_schedules_from_policy(&policy);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].mode, "flow");
    assert!(entries[0].enabled);
    for e in &entries {
        parse_daily_cron(&e.cron_local).unwrap();
    }
    assert_eq!(schedule_timezone_from_policy(&policy), "Asia/Ho_Chi_Minh");
}

#[test]
fn local_date_uses_configured_timezone_not_utc() {
    // 2026-06-01 20:00 UTC = 2026-06-02 03:00 Asia/Ho_Chi_Minh
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 20, 0, 0).unwrap();
    assert_eq!(local_date(now, "Asia/Ho_Chi_Minh"), "2026-06-02");
    assert_eq!(local_date(now, "UTC"), "2026-06-01");
    // -05:00 => 2026-06-01 15:00
    assert_eq!(local_date(now, "-05:00"), "2026-06-01");
}

#[test]
fn due_check_respects_timezone_and_cron_time() {
    let cron = "0 9 * * *";
    // 01:59 UTC = 08:59 +07 -> not due
    let before = Utc.with_ymd_and_hms(2026, 6, 1, 1, 59, 0).unwrap();
    assert!(!is_schedule_due(cron, "Asia/Ho_Chi_Minh", before).unwrap());
    // 02:00 UTC = 09:00 +07 -> due
    let at = Utc.with_ymd_and_hms(2026, 6, 1, 2, 0, 0).unwrap();
    assert!(is_schedule_due(cron, "Asia/Ho_Chi_Minh", at).unwrap());
    // 05:00 UTC = 00:00 -05 -> not due for 9:00 local
    let other_tz = Utc.with_ymd_and_hms(2026, 6, 1, 5, 0, 0).unwrap();
    assert!(!is_schedule_due(cron, "-05:00", other_tz).unwrap());
    // 14:00 UTC = 09:00 -05
    let other_due = Utc.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();
    assert!(is_schedule_due(cron, "-05:00", other_due).unwrap());
    assert!(is_schedule_due("bad", "Asia/Ho_Chi_Minh", at).is_err());
}

#[test]
fn next_run_at_rolls_to_tomorrow_after_firing() {
    let cron = "0 9 * * *";
    // 01:00 UTC = 08:00 +07, before 9:00 -> today 02:00 UTC
    let before = Utc.with_ymd_and_hms(2026, 6, 1, 1, 0, 0).unwrap();
    assert_eq!(
        next_run_at(cron, "Asia/Ho_Chi_Minh", before).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 1, 2, 0, 0).unwrap()
    );
    // exactly at 02:00 UTC -> next day
    let at = Utc.with_ymd_and_hms(2026, 6, 1, 2, 0, 0).unwrap();
    assert_eq!(
        next_run_at(cron, "Asia/Ho_Chi_Minh", at).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 2, 2, 0, 0).unwrap()
    );
    // 03:00 UTC -> next day
    let after = Utc.with_ymd_and_hms(2026, 6, 1, 3, 0, 0).unwrap();
    assert_eq!(
        next_run_at(cron, "Asia/Ho_Chi_Minh", after).unwrap(),
        Utc.with_ymd_and_hms(2026, 6, 2, 2, 0, 0).unwrap()
    );
    assert!(next_run_at("bad", "Asia/Ho_Chi_Minh", after).is_none());
}

#[test]
fn timezone_parser_supports_iana_and_fixed_offsets() {
    assert_eq!(parse_schedule_timezone("Asia/Ho_Chi_Minh").unwrap().local_minus_utc(), 7 * 3600);
    assert_eq!(parse_schedule_timezone("UTC").unwrap().local_minus_utc(), 0);
    assert_eq!(parse_schedule_timezone("+05:30").unwrap().local_minus_utc(), 5 * 3600 + 30 * 60);
    assert_eq!(parse_schedule_timezone("UTC-4").unwrap().local_minus_utc(), -4 * 3600);
    assert!(parse_schedule_timezone("Mars/Olympus").is_err());
    assert!(parse_schedule_timezone("").is_err());
}
