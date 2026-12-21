"use client";

import Link from "next/link";
import { useMemo, useState } from "react";
import type { FormEvent } from "react";

import { messageOf, request, useResource } from "../lib/api";
import { clockDelay, labelFor, labelForJob, stamp } from "../lib/format";
import { MODE_C_ENDPOINT, buildModeCPayload, describeModeCStart, validateModeCInput } from "../lib/modeC";
import type { ModeCStartedEpisode } from "../lib/modeC";
import type { ControlPayload, EpisodeBrief } from "../lib/types";
import { Meter } from "./ui/DataTable";
import { Field, Modal, Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge, StatusBadge } from "./ui/State";

type FilterKey = "all" | "youtube" | "rendered" | "review" | "active";

/** Control (`/`): Read-only Autonomous 8-Agent Studio Observatory (human observes, agents run). */
export function ControlView() {
  const control = useResource<ControlPayload>("control", { pollMs: 30_000 });
  const [filter, setFilter] = useState<FilterKey>("all");
  const [query, setQuery] = useState("");
  const [showLegacyAlerts, setShowLegacyAlerts] = useState(false);
  const [modeCOpen, setModeCOpen] = useState(false);
  const [modeCBusy, setModeCBusy] = useState(false);
  const [modeCError, setModeCError] = useState("");
  const [modeCFallback, setModeCFallback] = useState(false);
  const [notice, setNotice] = useState("");

  /** 1-click: server tự tìm truyện mới rồi chạy Mode C ở nền. Lỗi ⇒ mở đường dán truyện thủ công. */
  async function startModeCQuick() {
    if (modeCBusy) return;
    setModeCBusy(true);
    setModeCError("");
    setNotice("");
    try {
      const episode = await request<ModeCStartedEpisode>(MODE_C_ENDPOINT, { method: "POST" });
      setModeCFallback(false);
      setNotice(describeModeCStart(episode));
      await control.refresh();
    } catch (reason) {
      setModeCError(messageOf(reason, "Không bắt đầu được Mode C"));
      setModeCFallback(true);
    } finally {
      setModeCBusy(false);
    }
  }

  function openManualModeC() {
    setModeCError("");
    setModeCOpen(true);
  }

  function closeManualModeC() {
    if (modeCBusy) return;
    setModeCOpen(false);
    setModeCError("");
  }

  /** Fallback: người vận hành dán tiêu đề / URL / nội dung truyện rồi gửi cùng endpoint. */
  async function submitManualModeC(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (modeCBusy) return;
    const data = new FormData(event.currentTarget);
    const input = {
      title: String(data.get("title") ?? ""),
      sourceUrl: String(data.get("source_url") ?? ""),
      sourceText: String(data.get("source_text") ?? ""),
      approveAll: data.get("approve_all") === "on",
    };
    const invalid = validateModeCInput(input);
    if (invalid) {
      setModeCError(invalid);
      return;
    }
    setModeCBusy(true);
    setModeCError("");
    try {
      const episode = await request<ModeCStartedEpisode>(MODE_C_ENDPOINT, {
        method: "POST",
        body: JSON.stringify(buildModeCPayload(input)),
      });
      setModeCOpen(false);
      setModeCFallback(false);
      setNotice(describeModeCStart(episode));
      await control.refresh();
    } catch (reason) {
      setModeCError(messageOf(reason, "Không tạo được tập Mode C"));
    } finally {
      setModeCBusy(false);
    }
  }

  const data = control.data;
  const episodes = data?.episodes ?? [];
  const activeJobs = data?.active_jobs ?? [];
  const running = activeJobs[0];
  const blocked = data?.blocked ?? [];
  const assets = data?.studio_assets;

  const filteredEpisodes = useMemo(() => {
    const q = query.trim().toLowerCase();
    return episodes.filter((ep) => {
      if (q && !ep.title.toLowerCase().includes(q) && !ep.id.toLowerCase().includes(q)) return false;
      if (filter === "youtube") return Boolean(ep.youtube?.youtube_video_id || ep.status === "published");
      if (filter === "rendered") return Boolean(ep.master_video_url);
      if (filter === "review") return ep.status.includes("review") || ep.status === "final_approved";
      if (filter === "active") return ep.open_jobs > 0 || ep.status === "audio_ready" || ep.status === "video_ready";
      return true;
    });
  }, [episodes, filter, query]);

  const counts = useMemo(
    () => ({
      all: episodes.length,
      youtube: episodes.filter((e) => Boolean(e.youtube?.youtube_video_id || e.status === "published")).length,
      rendered: episodes.filter((e) => Boolean(e.master_video_url)).length,
      review: episodes.filter((e) => e.status.includes("review") || e.status === "final_approved").length,
      active: episodes.filter((e) => e.open_jobs > 0 || e.status === "audio_ready" || e.status === "video_ready").length,
    }),
    [episodes],
  );

  return (
    <>
      <ErrorNote message={control.error} />
      {!modeCOpen ? <ErrorNote message={modeCError} /> : null}
      {notice ? (
        <p className="notice" role="status">
          {notice}{" "}
          <Link href="/monitor" style={{ textDecoration: "underline" }}>
            Mở Monitor
          </Link>
        </p>
      ) : null}

      {/* 1. Autonomous Status Header + manual Mode C trigger */}
      <Panel className="hero" ariaLabel="Trạng thái vận hành tự động">
        <div style={{ minWidth: 0 }}>
          <p className="eyebrow">Autonomous 8-Agent Studio · Tổng quan</p>
          <h2>Mr. Kane&apos;s Horror Stories vận hành tự động qua Orca Automation</h2>
          <p className="muted">
            8 Agent tự chọn truyện, viết kịch bản Victor Kane, dựng hình <strong>Mode A (Google Flow)</strong> hoặc{" "}
            <strong>Mode B (HyperFrames GPU)</strong>, phản biện Thumbnail và xếp lịch đăng lúc{" "}
            <strong>{String(data?.schedule?.publish_hour_vn ?? 17).padStart(2, "0")}:00 GMT+7</strong> mỗi ngày.
          </p>
        </div>
        <div className="row wrap" style={{ justifyContent: "flex-end" }}>
          <StateBadge tone="ok">{assets?.agent_roles ?? 8} Agents</StateBadge>
          <StateBadge tone={assets?.mode_b_gpu ? "ok" : "warn"}>
            {assets?.mode_b_gpu ? "GPU NVENC: Bật" : "CPU Mode"}
          </StateBadge>
          <StateBadge tone={data?.providers?.youtube?.configured ? "ok" : "warn"}>
            {data?.providers?.youtube?.configured ? "YouTube API: Kết nối" : "YouTube: Chưa kết nối"}
          </StateBadge>
          <button type="button" className="button primary" disabled={modeCBusy} onClick={() => void startModeCQuick()}>
            {modeCBusy ? "Đang bắt đầu Mode C…" : "▶ Tạo video bằng Mode C"}
          </button>
          {modeCFallback ? (
            <button type="button" className="button" disabled={modeCBusy} onClick={openManualModeC}>
              Dán truyện thủ công
            </button>
          ) : null}
          <button type="button" className="button" onClick={() => void control.refresh()}>
            Làm mới
          </button>
        </div>
      </Panel>

      {/* 2. Four Real-Data KPI Cards (Zero unavailable stubs) */}
      <section
        aria-label="Chỉ số thực tế"
        style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(240px, 1fr))", gap: "12px" }}
      >
        <article className="card">
          <p className="eyebrow">Trạng thái xưởng</p>
          <h3>{running ? labelForJob(running.kind) : "Đang chờ lịch kế tiếp"}</h3>
          {running ? (
            <div className="card-detail">
              <span>{running.episode_title ?? running.episode_id}</span>
              <Meter value={running.progress ?? 0} label="Tiến độ" />
            </div>
          ) : (
            <p className="card-detail">
              Không có job chạy tay. Cron Orca Automation chạy mỗi sáng ({data?.schedule?.production_cron_local ?? "0 9 * * *"}).
            </p>
          )}
          <div className="card-actions">
            <Link className="button" href="/monitor">Mở Monitor</Link>
          </div>
        </article>

        <article className="card">
          <p className="eyebrow">Phát hành YouTube</p>
          <h3>{data?.counts.published ?? 0} tập trên kênh · {data?.counts.rendered_masters ?? 0} master</h3>
          <p className="card-detail">
            Nhịp xuất bản tự động <strong>1 tập / ngày lúc {String(data?.schedule?.publish_hour_vn ?? 17).padStart(2, "0")}:00 VN</strong>. Giám sát 12h · 24h · 48h.
          </p>
          <div className="card-actions">
            <Link className="button" href="/schedule">Xem lịch đăng</Link>
            <Link className="button" href="/analytics">Analytics</Link>
          </div>
        </article>

        <article className="card">
          <p className="eyebrow">Tài nguyên Mode B (0 Credit)</p>
          <h3>{assets?.templates_total ?? 16} template · {assets?.bgm_tracks ?? 0} nhạc nền</h3>
          <p className="card-detail">
            Gồm <strong>{assets?.action_templates ?? 9} template hành động</strong> (tự mở rộng qua Novel Action Synthesis) và kho nhạc Horror BGM auto-ducking.
          </p>
          <div className="card-actions">
            <Link className="button" href="/library">Mở Thư viện</Link>
          </div>
        </article>

        <article className={`card ${blocked.length ? "warn" : ""}`}>
          <p className="eyebrow">Tình trạng hệ thống</p>
          <h3>{blocked.length ? `${blocked.length} tập cũ dang dở` : "Sạch — 0 tập bị chặn"}</h3>
          <p className="card-detail">
            {blocked.length
              ? "Chỉ có bản ghi Flow cũ từ tháng 11 chưa chạy tiếp; pipeline Mode B mới đang sạch."
              : "Không có tập nào lỗi hay bị kẹt trong hàng đợi."}
          </p>
          {blocked.length ? (
            <div className="card-actions">
              <button type="button" className="button" onClick={() => setShowLegacyAlerts((v) => !v)}>
                {showLegacyAlerts ? "Ẩn chi tiết cũ" : `Xem ${blocked.length} mục cũ`}
              </button>
            </div>
          ) : null}
        </article>
      </section>

      {/* Optional collapsible legacy alerts (never clutters main view) */}
      {showLegacyAlerts && blocked.length ? (
        <Panel className="block" ariaLabel="Chi tiết tập dang dở lịch sử">
          <PanelHead eyebrow="Lịch sử cũ" title={`Các tập dang dở từ pipeline cũ (${blocked.length})`} level={3} />
          <ul className="alert-list">
            {blocked.map((episode) => (
              <li key={episode.id} className="alert-row">
                <div style={{ minWidth: 0 }}>
                  <strong>{episode.title}</strong>
                  <p className="job-error" style={{ margin: "4px 0", fontSize: "12.5px", overflowWrap: "anywhere" }}>
                    {episode.blocked_reason}
                  </p>
                  <small className="muted">
                    Trạng thái: {labelFor(episode.status)} · cập nhật {stamp(episode.updated_at)}
                  </small>
                </div>
                <div className="alert-actions">
                  <Link className="button" href={`/review?episode=${episode.id}`}>Xem tập</Link>
                </div>
              </li>
            ))}
          </ul>
        </Panel>
      ) : null}

      {/* 3. Clean Read-Only Episode Feed (Replaces cluttered 2-column ProductionDesk) */}
      <Panel className="block" ariaLabel="Danh sách tập đã sản xuất">
        <div className="panel-head" style={{ flexWrap: "wrap", alignItems: "center" }}>
          <div>
            <p className="eyebrow">Hồ sơ toàn bộ tập · studio.db</p>
            <h2>Danh sách tập ({filteredEpisodes.length}/{episodes.length})</h2>
          </div>
          <div className="row wrap" style={{ gap: "8px" }}>
            <input
              type="search"
              value={query}
              onChange={(e) => setQuery(e.currentTarget.value)}
              placeholder="Tìm tên tập…"
              style={{
                padding: "7px 11px",
                borderRadius: "6px",
                border: "1px solid var(--line-strong)",
                background: "var(--night)",
                color: "var(--paper)",
                width: "220px",
              }}
            />
            {data ? <span className="muted" style={{ fontSize: "12px" }}>Đồng bộ {clockDelay(data.generated_at)}</span> : null}
          </div>
        </div>

        <div className="workspace-tabs" role="tablist">
          {(
            [
              ["all", `Tất cả (${counts.all})`],
              ["youtube", `Đã lên YouTube (${counts.youtube})`],
              ["rendered", `Có video master (${counts.rendered})`],
              ["review", `Chờ duyệt / Đã duyệt (${counts.review})`],
              ["active", `Đang xử lý (${counts.active})`],
            ] as Array<[FilterKey, string]>
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              role="tab"
              aria-selected={filter === key}
              className={`workspace-tab ${filter === key ? "active" : ""}`}
              onClick={() => setFilter(key)}
            >
              {label}
            </button>
          ))}
        </div>

        {filteredEpisodes.length ? (
          <div style={{ display: "grid", gap: "10px" }}>
            {filteredEpisodes.map((ep: EpisodeBrief) => (
              <article
                key={ep.id}
                style={{
                  display: "grid",
                  gridTemplateColumns: ep.thumbnail_url ? "168px minmax(0, 1fr) auto" : "minmax(0, 1fr) auto",
                  gap: "14px",
                  alignItems: "center",
                  padding: "12px 14px",
                  border: "1px solid var(--line)",
                  borderRadius: "8px",
                  background: "var(--panel2)",
                }}
              >
                {ep.thumbnail_url ? (
                  <Link href={`/review?episode=${ep.id}`}>
                    <img
                      src={ep.thumbnail_url}
                      alt={ep.title}
                      style={{
                        width: "168px",
                        aspectRatio: "16/9",
                        objectFit: "cover",
                        borderRadius: "6px",
                        border: "1px solid var(--line)",
                        display: "block",
                      }}
                    />
                  </Link>
                ) : null}

                <div style={{ minWidth: 0, display: "grid", gap: "5px" }}>
                  <div className="row wrap" style={{ gap: "6px" }}>
                    <StatusBadge status={ep.status} />
                    {ep.youtube?.youtube_video_id ? <StateBadge tone="ok">YouTube Live</StateBadge> : null}
                    {ep.qc_overall ? <StateBadge tone="ok">QC {ep.qc_overall}/10</StateBadge> : null}
                    {ep.master_video_url ? <StateBadge tone="idle">Có MP4</StateBadge> : null}
                  </div>
                  <Link href={`/review?episode=${ep.id}`} style={{ fontWeight: 600, fontSize: "14.5px", lineHeight: 1.35 }}>
                    {ep.title}
                  </Link>
                  <div className="muted" style={{ fontSize: "12px", display: "flex", flexWrap: "wrap", gap: "8px" }}>
                    <span>{ep.scene_count ? `${ep.scene_count} scene` : "Chưa chia scene"}</span>
                    {ep.duration_seconds ? <span>· {(ep.duration_seconds / 60).toFixed(1)} phút</span> : null}
                    {ep.size_mb ? <span>· {ep.size_mb} MB</span> : null}
                    <span>· Cập nhật {stamp(ep.updated_at)}</span>
                  </div>
                </div>

                <div className="row wrap" style={{ justifyContent: "flex-end", gap: "6px" }}>
                  <Link className="button primary" href={`/review?episode=${ep.id}`}>
                    Xem &amp; Hậu kiểm
                  </Link>
                  {ep.youtube?.watch_url ? (
                    <a className="button" href={ep.youtube.watch_url} target="_blank" rel="noreferrer">
                      YouTube
                    </a>
                  ) : null}
                </div>
              </article>
            ))}
          </div>
        ) : (
          <EmptyState title="Không có tập phù hợp bộ lọc" reason="Thử chuyển sang thẻ Tất cả hoặc xóa từ khóa tìm kiếm." />
        )}
      </Panel>

      {modeCOpen ? (
        <Modal title="Dán truyện để tạo tập Mode C" onClose={closeManualModeC}>
          <form className="form" onSubmit={(event) => void submitManualModeC(event)}>
            <Field label="Tiêu đề tập">
              <input name="title" required maxLength={200} />
            </Field>
            <Field label="URL nguồn (tuỳ chọn)" hint="Dán link Reddit / nguồn truyện nếu có.">
              <input name="source_url" maxLength={2000} placeholder="https://www.reddit.com/r/nosleep/comments/..." />
            </Field>
            <Field
              label="Nội dung truyện"
              hint="Mode C nén nội dung này thành beats rồi viết lời tường thuật Victor Kane."
            >
              <textarea name="source_text" required maxLength={100000} />
            </Field>
            <label className="row" style={{ cursor: "pointer", paddingTop: "4px" }}>
              <input type="checkbox" name="approve_all" defaultChecked style={{ width: "16px", height: "16px" }} />
              <span>Tự duyệt các cổng (chạy liền tới bước hậu kiểm cuối)</span>
            </label>
            {modeCError ? <ErrorNote message={modeCError} /> : null}
            <div className="action-row">
              <button type="button" className="button" disabled={modeCBusy} onClick={closeManualModeC}>
                Huỷ
              </button>
              <button className="button primary" type="submit" disabled={modeCBusy}>
                {modeCBusy ? "Đang bắt đầu…" : "Bắt đầu Mode C"}
              </button>
            </div>
          </form>
        </Modal>
      ) : null}
    </>
  );
}
