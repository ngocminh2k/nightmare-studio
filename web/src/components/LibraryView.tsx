"use client";

import Link from "next/link";

import { useResource } from "../lib/api";
import { labelFor, stamp } from "../lib/format";
import type { LibraryPayload } from "../lib/types";
import { Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge, StatusBadge } from "./ui/State";

/** Library (`/library`): real rendered episodes, Horror BGM player, and Mode B templates. */
export function LibraryView() {
  const library = useResource<LibraryPayload>("library", { pollMs: 30_000 });
  const data = library.data;
  const episodes = data?.rendered_episodes ?? [];
  const tracks = data?.music_tracks ?? [];
  const templates = data?.templates ?? [];
  const actionCount = templates.filter((t) => t.is_action).length;

  return (
    <>
      <ErrorNote message={library.error} />

      <Panel className="block" ariaLabel="Tập đã xuất bản">
        <PanelHead eyebrow="Rendered Masters" title={`Kho tập đã render (${episodes.length})`} />
        {episodes.length ? (
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(320px, 1fr))", gap: "1rem" }}>
            {episodes.map((ep) => (
              <article
                key={ep.id}
                style={{
                  border: "1px solid var(--line, rgba(255,255,255,0.12))",
                  borderRadius: "10px",
                  overflow: "hidden",
                  background: "rgba(255,255,255,0.02)",
                  display: "flex",
                  flexDirection: "column",
                }}
              >
                {ep.thumbnail_url ? (
                  <img
                    src={ep.thumbnail_url}
                    alt={ep.title}
                    style={{ width: "100%", aspectRatio: "16/9", objectFit: "cover", display: "block" }}
                  />
                ) : null}
                <div style={{ padding: "0.85rem", display: "flex", flexDirection: "column", gap: "0.5rem" }}>
                  <div className="row wrap" style={{ justifyContent: "space-between" }}>
                    <StatusBadge status={ep.status} />
                    {ep.size_mb ? <span className="muted">{ep.size_mb} MB</span> : null}
                  </div>
                  <strong style={{ lineHeight: 1.35 }}>{ep.title}</strong>
                  <div className="muted" style={{ fontSize: "0.85rem" }}>
                    {ep.scene_count ? `${ep.scene_count} scene` : "—"}
                    {ep.duration_seconds ? ` · ${(ep.duration_seconds / 60).toFixed(1)} phút` : ""}
                    {` · ${ep.qc_frames.length} ảnh QC · ${stamp(ep.updated_at)}`}
                  </div>
                  <div className="row wrap" style={{ gap: "0.5rem", marginTop: "0.25rem" }}>
                    <Link className="button primary" href={`/review?episode=${ep.id}`}>
                      Mở xem &amp; Hậu kiểm
                    </Link>
                    {ep.youtube?.watch_url ? (
                      <a className="button" href={ep.youtube.watch_url} target="_blank" rel="noreferrer">
                        YouTube ↗
                      </a>
                    ) : null}
                  </div>
                </div>
              </article>
            ))}
          </div>
        ) : (
          <EmptyState title="Chưa có video master" reason="Thư mục data/outputs/ chưa có file final_master_with_voiceover.mp4." />
        )}
      </Panel>

      <div className="columns-2">
        <Panel className="block" ariaLabel="Nhạc nền kinh dị">
          <PanelHead eyebrow="Horror BGM (D-126)" title={`Kho nhạc nền tái dùng (${tracks.length})`} level={3} />
          <p className="muted" style={{ marginBottom: "0.75rem", fontSize: "0.88rem" }}>
            Thả file `.mp3`/`.wav` tạo từ Google Flow Music vào <code>data/assets/music/</code> — pipeline tự trộn auto-ducking dưới giọng Victor Kane.
          </p>
          {tracks.length ? (
            <ul className="queue-list">
              {tracks.map((track) => (
                <li key={track.name} style={{ flexDirection: "column", alignItems: "stretch", gap: "0.45rem" }}>
                  <div className="row" style={{ justifyContent: "space-between" }}>
                    <strong>{track.name}</strong>
                    <span className="muted">{track.size_kb} KB</span>
                  </div>
                  <audio controls preload="none" src={track.audio_url} style={{ width: "100%", height: "34px" }} />
                </li>
              ))}
            </ul>
          ) : (
            <EmptyState title="Kho nhạc đang trống" reason="Chưa có file âm thanh trong data/assets/music/." />
          )}
        </Panel>

        <Panel className="block" ariaLabel="Mode B Templates">
          <PanelHead
            eyebrow="HyperFrames Mode B (D-128)"
            title={`${templates.length} template (${actionCount} hành động)`}
            level={3}
          />
          <ul className="queue-list" style={{ maxHeight: "420px", overflowY: "auto" }}>
            {templates.map((tpl) => (
              <li key={tpl.template} style={{ flexDirection: "column", alignItems: "flex-start", gap: "0.25rem" }}>
                <div className="row wrap" style={{ gap: "0.5rem" }}>
                  <code>{tpl.template}</code>
                  <StateBadge tone={tpl.is_action ? "ok" : "idle"}>
                    {tpl.is_action ? "Action" : "Core"}
                  </StateBadge>
                </div>
                <span className="muted" style={{ fontSize: "0.82rem" }}>
                  Assets: {tpl.asset_placeholders.length ? tpl.asset_placeholders.join(", ") : "chỉ biến CSS"}
                </span>
              </li>
            ))}
          </ul>
        </Panel>
      </div>
    </>
  );
}
