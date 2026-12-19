"use client";

import Link from "next/link";
import { useState } from "react";

import { messageOf, request, useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { AnalyticsPayload } from "../lib/types";
import { DataTable } from "./ui/DataTable";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

function formatCompactNumber(value?: number | null): string {
  if (!value || value <= 0) return "—";
  if (value >= 1_000_000_000) return `${(value / 1_000_000_000).toFixed(2)}B`;
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`;
  if (value >= 1_000) return `${(value / 1_000).toFixed(1)}K`;
  return String(value);
}

/** Analytics (`/analytics`): live YouTube Watchdog 12h/24h/48h, D-127 Retention loop, Live Benchmarks & Learnings. */
export function AnalyticsView() {
  const analytics = useResource<AnalyticsPayload>("analytics", { pollMs: 60_000 });
  const [watchdogBusy, setWatchdogBusy] = useState(false);
  const [benchBusy, setBenchBusy] = useState(false);
  const [learningBusy, setLearningBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [actionError, setActionError] = useState("");

  // Optional Studio CTR/Impressions check form (YouTube API doesn't expose impressions/CTR directly)
  const [ctrEpId, setCtrEpId] = useState("");
  const [ctrHours, setCtrHours] = useState("12");
  const [ctrImpressions, setCtrImpressions] = useState("");
  const [ctrPct, setCtrPct] = useState("");

  // Quick manual Channel Learning form (auto-injected into next episode's script prompt)
  const [learningCategory, setLearningCategory] = useState("packaging");
  const [learningText, setLearningText] = useState("");

  const data = analytics.data;
  const published = data?.published_videos ?? [];
  const checkpoints = data?.checkpoints ?? [];
  const learnings = data?.learnings ?? [];
  const benchmarks = data?.benchmarks ?? [];
  const retentionFb = data?.retention?.feedback;
  const watchdog = data?.watchdog;

  async function handleRunWatchdog(single = false) {
    setWatchdogBusy(true);
    setActionError("");
    setNotice("");
    try {
      const body: Record<string, unknown> = single
        ? {
            episode_id: ctrEpId || published[0]?.episode_id,
            checkpoint_hours: Number(ctrHours),
            impressions: ctrImpressions ? Number(ctrImpressions) : undefined,
            ctr_pct: ctrPct ? Number(ctrPct) : undefined,
          }
        : { include_scheduled: true };
      const res = await request<{ checked_count: number; error_count: number }>("analytics/watchdog/run", {
        method: "POST",
        body: JSON.stringify(body),
      });
      setNotice(`Watchdog đã quét ${res.checked_count} video (${res.error_count} lỗi) và cập nhật bảng checkpoint + bài học.`);
      if (single) {
        setCtrImpressions("");
        setCtrPct("");
      }
      await analytics.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không chạy được Channel Manager Watchdog"));
    } finally {
      setWatchdogBusy(false);
    }
  }

  async function handleRefreshBenchmarks() {
    setBenchBusy(true);
    setActionError("");
    setNotice("");
    try {
      const res = await request<{ channels: unknown[] }>("analytics/benchmarks/refresh", { method: "POST" });
      setNotice(`Đã cập nhật số liệu thật từ YouTube cho ${res.channels?.length ?? 0} kênh đối thủ chuẩn ngách.`);
      await analytics.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không quét được số liệu đối thủ"));
    } finally {
      setBenchBusy(false);
    }
  }

  async function handleAddLearning() {
    if (!learningText.trim()) return;
    setLearningBusy(true);
    setActionError("");
    setNotice("");
    try {
      await request("analytics/learnings", {
        method: "POST",
        body: JSON.stringify({ category: learningCategory, lesson: learningText.trim() }),
      });
      setLearningText("");
      setNotice("Đã lưu bài học vào bộ nhớ kênh — tập Mode C tiếp theo sẽ tự áp dụng.");
      await analytics.refresh();
    } catch (err) {
      setActionError(messageOf(err, "Không lưu được bài học"));
    } finally {
      setLearningBusy(false);
    }
  }

  return (
    <>
      <ErrorNote message={analytics.error || actionError} />
      {notice ? (
        <Panel className="block" ariaLabel="Thông báo">
          <div className="row wrap" style={{ gap: "0.5rem", alignItems: "center" }}>
            <StateBadge tone="ok">Đã cập nhật</StateBadge>
            <span>{notice}</span>
          </div>
        </Panel>
      ) : null}

      <Panel className="block" ariaLabel="YouTube OAuth & Releases">
        <PanelHead eyebrow="Mr. Kane's Horror Stories" title={`Video trên YouTube (${published.length})`} level={2} />
        <div className="row wrap" style={{ gap: "0.65rem", marginBottom: "0.85rem", justifyContent: "space-between", alignItems: "center" }}>
          <div className="row wrap" style={{ gap: "0.55rem", alignItems: "center" }}>
            <StateBadge tone={data?.youtube.configured ? "ok" : "warn"}>
              {data?.youtube.configured ? "YouTube OAuth + Analytics: ĐÃ KẾT NỐI" : "Chưa cấu hình OAuth"}
            </StateBadge>
            <StateBadge tone={watchdog?.auto_enabled ? "ok" : "idle"}>
              {watchdog?.auto_enabled
                ? `Auto Watchdog: BẬT (${watchdog.interval_minutes ?? 60}p/lần)`
                : "Watchdog: Sẵn sàng quét"}
            </StateBadge>
            <StateBadge tone={data?.strategy_loop_wired ? "ok" : "warn"}>
              {data?.strategy_loop_wired ? "D-127 Loop: Đã nối vào kịch bản Mode C" : "D-127 chưa nối"}
            </StateBadge>
            <span className="muted">
              {checkpoints.length} checkpoint · {learnings.length} bài học
              {watchdog?.last_scan_at ? ` · Quét gần nhất: ${stamp(watchdog.last_scan_at)}` : ""}
            </span>
          </div>
          <div className="row wrap" style={{ gap: "0.5rem" }}>
            <button
              type="button"
              className="button primary"
              disabled={watchdogBusy}
              onClick={() => void handleRunWatchdog(false)}
            >
              {watchdogBusy ? "Đang quét YouTube..." : "Quét Watchdog 12h/24h/48h ngay"}
            </button>
            <button
              type="button"
              className="button"
              disabled={benchBusy}
              onClick={() => void handleRefreshBenchmarks()}
            >
              {benchBusy ? "Đang quét đối thủ..." : "Quét số liệu 4 đối thủ"}
            </button>
          </div>
        </div>
        {published.length ? (
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(340px, 1fr))", gap: "1rem" }}>
            {published.map((v) => (
              <div
                key={v.episode_id}
                style={{
                  border: "1px solid var(--line, rgba(255,255,255,0.12))",
                  borderRadius: "10px",
                  padding: "0.75rem",
                  display: "flex",
                  gap: "0.75rem",
                  alignItems: "center",
                }}
              >
                {v.thumbnail_url ? (
                  <img
                    src={v.thumbnail_url}
                    alt={v.title ?? v.episode_title}
                    style={{ width: "136px", aspectRatio: "16/9", objectFit: "cover", borderRadius: "6px" }}
                  />
                ) : null}
                <div style={{ flex: 1, minWidth: 0 }}>
                  <strong style={{ display: "block", marginBottom: "0.3rem" }}>{v.title ?? v.episode_title}</strong>
                  <div className="row wrap" style={{ gap: "0.45rem" }}>
                    <Link className="button" href={`/review?episode=${v.episode_id}`}>Hậu kiểm</Link>
                    {v.watch_url ? (
                      <a className="button primary" href={v.watch_url} target="_blank" rel="noreferrer">YouTube ↗</a>
                    ) : null}
                    {v.studio_url ? (
                      <a className="button" href={v.studio_url} target="_blank" rel="noreferrer">Studio ↗</a>
                    ) : null}
                  </div>
                </div>
              </div>
            ))}
          </div>
        ) : (
          <EmptyState title="Chưa có video nào đẩy lên YouTube" reason="Chưa có file youtube_publication.json." />
        )}
      </Panel>

      <div className="columns-2">
        <Panel className="block" ariaLabel="Checkpoints 12h/24h/48h">
          <PanelHead eyebrow="Channel Manager Watchdog" title={`Mốc 12h / 24h / 48h (${checkpoints.length})`} level={3} />
          {checkpoints.length ? (
            <DataTable
              caption="Checkpoint hậu kiểm"
              rows={checkpoints}
              rowKey={(row) => row.id}
              columns={[
                { key: "checkpoint_hours", label: "Mốc", render: (r) => `${r.checkpoint_hours}h` },
                { key: "video_id", label: "Video ID" },
                { key: "views", label: "Views", render: (r) => String(r.metrics?.views ?? "—") },
                {
                  key: "ctr_pct",
                  label: "CTR / AVP",
                  render: (r) => {
                    const ctr = r.metrics?.ctr_pct != null ? `${r.metrics.ctr_pct}%` : "—";
                    const avp = r.metrics?.avg_view_pct != null ? `${Number(r.metrics.avg_view_pct).toFixed(1)}%` : "—";
                    return `${ctr} / ${avp}`;
                  },
                },
                {
                  key: "health",
                  label: "Chẩn đoán",
                  render: (r) => r.diagnosis?.recommended_action ?? r.diagnosis?.health ?? "—",
                },
                { key: "captured_at", label: "Ghi lúc", render: (r) => stamp(r.captured_at) },
              ]}
              empty={<EmptyState title="Chưa có checkpoint" reason="Bấm 'Quét Watchdog 12h/24h/48h ngay' ở trên." />}
            />
          ) : (
            <EmptyState
              title="Chưa có bản ghi Watchdog"
              reason="Bấm 'Quét Watchdog 12h/24h/48h ngay' ở trên để kéo views/retention trực tiếp từ YouTube."
            />
          )}

          {published.length ? (
            <div style={{ marginTop: "0.85rem", paddingTop: "0.75rem", borderTop: "1px solid rgba(255,255,255,0.1)" }}>
              <div className="muted" style={{ fontSize: "0.82rem", marginBottom: "0.45rem" }}>
                Nhập nhanh Impressions / CTR% từ YouTube Studio để Watchdog quyết định có đổi Thumbnail B hay không:
              </div>
              <div className="row wrap" style={{ gap: "0.45rem", alignItems: "center" }}>
                <select
                  value={ctrEpId || published[0]?.episode_id || ""}
                  onChange={(e) => setCtrEpId(e.target.value)}
                  style={{ maxWidth: "210px" }}
                >
                  {published.map((v) => (
                    <option key={v.episode_id} value={v.episode_id}>
                      {(v.title ?? v.episode_title).slice(0, 36)}
                    </option>
                  ))}
                </select>
                <select value={ctrHours} onChange={(e) => setCtrHours(e.target.value)} style={{ width: "74px" }}>
                  <option value="12">12h</option>
                  <option value="24">24h</option>
                  <option value="48">48h</option>
                </select>
                <input
                  type="number"
                  placeholder="Impressions"
                  value={ctrImpressions}
                  onChange={(e) => setCtrImpressions(e.target.value)}
                  style={{ width: "110px" }}
                />
                <input
                  type="number"
                  step="0.1"
                  placeholder="CTR %"
                  value={ctrPct}
                  onChange={(e) => setCtrPct(e.target.value)}
                  style={{ width: "86px" }}
                />
                <button
                  type="button"
                  className="button"
                  disabled={watchdogBusy}
                  onClick={() => void handleRunWatchdog(true)}
                >
                  Chẩn đoán CTR
                </button>
              </div>
            </div>
          ) : null}
        </Panel>

        <Panel className="block" ariaLabel="Retention Feedback">
          <PanelHead eyebrow="Retention -> Strategy (D-127)" title="Chỉ thị sửa kịch bản tự động" level={3} />
          <div className="row wrap" style={{ gap: "0.5rem", marginBottom: "0.6rem" }}>
            <StateBadge tone="ok">Tự bơm vào write_script Mode C</StateBadge>
            {retentionFb?.hook_30s_retention != null ? (
              <StateBadge tone={retentionFb.hook_30s_retention >= 0.65 ? "ok" : "warn"}>
                Hook 30s: {(retentionFb.hook_30s_retention * 100).toFixed(1)}%
              </StateBadge>
            ) : null}
          </div>
          {retentionFb?.content_directives?.length ? (
            <ul className="decision-list">
              {retentionFb.content_directives.map((dir, i) => (
                <li key={i}>
                  <div className="row">
                    <strong>{dir.target_role}</strong>
                    <StateBadge tone={dir.priority === "high" ? "warn" : "ok"}>{dir.priority}</StateBadge>
                  </div>
                  <p>{dir.instruction}</p>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Đang chờ đường cong Retention đầu tiên"
              reason={data?.retention?.detail ?? "Khi YouTube Analytics trả audienceWatchRatio (sau ~24h Public), các chỉ thị sửa kịch bản sẽ tự lưu ở đây và bơm vào tập tiếp theo."}
            />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Đối thủ benchmark">
          <PanelHead eyebrow="Benchmark Channels" title={`Đối thủ chuẩn ngách (${benchmarks.length})`} level={3} />
          {data?.benchmarks_generated_at ? (
            <div className="muted" style={{ fontSize: "0.8rem", marginBottom: "0.55rem" }}>
              Cập nhật YouTube thật lúc: {stamp(data.benchmarks_generated_at)}
            </div>
          ) : null}
          <ul className="queue-list">
            {benchmarks.map((b) => (
              <li key={b.handle} style={{ flexDirection: "column", alignItems: "stretch", gap: "0.35rem" }}>
                <div className="row wrap" style={{ justifyContent: "space-between", gap: "0.4rem" }}>
                  <div>
                    <a href={b.channel_url ?? `https://www.youtube.com/${b.handle}`} target="_blank" rel="noreferrer">
                      <strong>{b.title && b.title !== b.handle ? `${b.title} (${b.handle})` : b.handle} ↗</strong>
                    </a>
                    <div className="muted" style={{ fontSize: "0.82rem" }}>{b.focus}</div>
                  </div>
                  {b.subscribers ? (
                    <div className="row wrap" style={{ gap: "0.35rem" }}>
                      <StateBadge tone="ok">{formatCompactNumber(b.subscribers)} subs</StateBadge>
                      <StateBadge tone="idle">{formatCompactNumber(b.total_views)} views</StateBadge>
                    </div>
                  ) : null}
                </div>
                {b.top_videos?.length ? (
                  <div style={{ display: "grid", gap: "0.25rem", paddingLeft: "0.5rem", borderLeft: "2px solid rgba(255,255,255,0.12)" }}>
                    {b.top_videos.slice(0, 2).map((tv) => (
                      <div key={tv.video_id} className="row wrap" style={{ justifyContent: "space-between", fontSize: "0.82rem", gap: "0.4rem" }}>
                        <a href={tv.watch_url ?? `https://www.youtube.com/watch?v=${tv.video_id}`} target="_blank" rel="noreferrer">
                          {tv.title}
                        </a>
                        <span className="muted">{formatCompactNumber(tv.views)} views</span>
                      </div>
                    ))}
                  </div>
                ) : null}
              </li>
            ))}
          </ul>
        </Panel>

        <Panel className="block" ariaLabel="Bài học kênh">
          <PanelHead eyebrow="Channel Learnings" title={`Bộ nhớ bài học (${learnings.length})`} level={3} />
          <div className="row wrap" style={{ gap: "0.45rem", marginBottom: "0.75rem" }}>
            <select
              value={learningCategory}
              onChange={(e) => setLearningCategory(e.target.value)}
              style={{ width: "120px" }}
            >
              <option value="packaging">packaging</option>
              <option value="hook">hook</option>
              <option value="pacing">pacing</option>
              <option value="thumbnail">thumbnail</option>
              <option value="seo">seo</option>
            </select>
            <input
              type="text"
              placeholder="Thêm bài học cho tập tiếp theo (tự tiêm vào prompt Mode C)..."
              value={learningText}
              onChange={(e) => setLearningText(e.target.value)}
              style={{ flex: "1 1 200px" }}
            />
            <button
              type="button"
              className="button"
              disabled={learningBusy || !learningText.trim()}
              onClick={() => void handleAddLearning()}
            >
              {learningBusy ? "Đang lưu..." : "Lưu bài học"}
            </button>
          </div>
          {learnings.length ? (
            <ul className="queue-list">
              {learnings.map((l) => (
                <li key={l.id} style={{ flexDirection: "column", alignItems: "flex-start", gap: "0.2rem" }}>
                  <div className="row" style={{ gap: "0.45rem" }}>
                    <StateBadge tone="idle">{l.category}</StateBadge>
                    <span className="muted" style={{ fontSize: "0.8rem" }}>{stamp(l.created_at)}</span>
                  </div>
                  <span>{l.lesson}</span>
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState
              title="Bộ nhớ đang sẵn sàng"
              reason="Chạy Watchdog hoặc thêm bài học trực tiếp ở trên — mọi bài học sẽ tự được tiêm vào prompt kịch bản tập sau."
            />
          )}
        </Panel>
      </div>
    </>
  );
}
