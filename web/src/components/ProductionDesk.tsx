"use client";

import { FormEvent, useCallback, useEffect, useMemo, useState } from "react";

import { apiPath, messageOf, request, upload, useResource } from "../lib/api";
import { labelFor, labelForJob, stamp, toneForStatus } from "../lib/format";
import {
  Episode,
  Job,
  Providers,
  Scene,
} from "../lib/types";
import {
  episodeFlow,
  flowIndex,
  nextOperation,
  QueueFilter,
  stateTransitions,
  visibleEpisodes,
} from "../lib/production";
import { DataTable, Meter } from "./ui/DataTable";
import { Field, Modal, Panel, PanelHead } from "./ui/Panel";
import { EmptyState, StateBadge, StatusBadge } from "./ui/State";

type Details = { jobs: Job[]; reviews: Array<{ gate: string; decision: string; note?: string; created_at?: string }> };

const filters: Array<{ key: QueueFilter; label: string }> = [
  { key: "all", label: "Tất cả" },
  { key: "running", label: "Đang chạy" },
  { key: "review", label: "Chờ duyệt" },
  { key: "failed", label: "Có lỗi" },
  { key: "final", label: "Bản cuối" },
  { key: "published", label: "Đã đăng" },
];

/**
 * The operator desk: episode queue on the left, the selected episode's workflow on the
 * right. This is the reused core of the old single-page UI, now mounted inside Control.
 */
export function ProductionDesk({ refreshToken = 0 }: { refreshToken?: number }) {
  const [episodes, setEpisodes] = useState<Episode[]>([]);
  const [providers, setProviders] = useState<Providers>({});
  const [selectedId, setSelectedId] = useState<string>();
  const [details, setDetails] = useState<Record<string, Details>>({});
  const [filter, setFilter] = useState<QueueFilter>("all");
  const [notice, setNotice] = useState("Đang tải hồ sơ sản xuất…");
  const [error, setError] = useState("");
  const [projectDialog, setProjectDialog] = useState(false);
  const [reviewGate, setReviewGate] = useState<string>();

  const loadDetails = useCallback(async (episodeId: string) => {
    try {
      const [jobs, reviews] = await Promise.all([
        request<Job[]>(`episodes/${episodeId}/jobs`),
        request<Details["reviews"]>(`episodes/${episodeId}/reviews`),
      ]);
      setDetails((old) => ({ ...old, [episodeId]: { jobs, reviews } }));
    } catch (reason) {
      setError(messageOf(reason, "Không tải được chi tiết tập"));
    }
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [loadedEpisodes, loadedProviders] = await Promise.all([
        request<Episode[]>("episodes"),
        request<Providers>("providers"),
      ]);
      setEpisodes(loadedEpisodes);
      setProviders(loadedProviders);
      setSelectedId((old) =>
        old && loadedEpisodes.some((episode) => episode.id === old) ? old : loadedEpisodes[0]?.id,
      );
      setNotice(`Đã đọc ${loadedEpisodes.length} tập từ studio.db`);
      setError("");
    } catch (reason) {
      setError(messageOf(reason, "Không gọi được API"));
      setNotice("API không phản hồi");
    }
  }, []);

  useEffect(() => {
    let active = true;
    void Promise.resolve().then(() => {
      if (active) void refresh();
    });
    return () => {
      active = false;
    };
  }, [refresh, refreshToken]);

  useEffect(() => {
    if (!selectedId) return;
    let active = true;
    void Promise.resolve().then(() => {
      if (active) void loadDetails(selectedId);
    });
    return () => {
      active = false;
    };
  }, [selectedId, loadDetails, refreshToken]);

  const selected = episodes.find((episode) => episode.id === selectedId);
  const jobsByEpisode = useMemo(
    () => Object.fromEntries(Object.entries(details).map(([id, value]) => [id, value.jobs])),
    [details],
  );
  const queue = visibleEpisodes(episodes, filter, jobsByEpisode);

  const reloadSelected = useCallback(async () => {
    await refresh();
    if (selectedId) await loadDetails(selectedId);
  }, [refresh, loadDetails, selectedId]);

  const runJob = async (kind: string) => {
    if (!selected) return;
    try {
      setError("");
      setNotice(`Đang chạy ${labelForJob(kind)}…`);
      await request(`episodes/${selected.id}/jobs/${kind}/run`, { method: "POST" });
      await reloadSelected();
      setNotice(`${labelForJob(kind)} đã chạy xong`);
    } catch (reason) {
      setError(messageOf(reason, "Job thất bại"));
    }
  };

  const transitionEpisode = async (target: string) => {
    if (!selected) return;
    try {
      setError("");
      await request(`episodes/${selected.id}/transition/${encodeURIComponent(target)}`, { method: "POST" });
      await reloadSelected();
      setNotice(`Đã chuyển tập sang "${labelFor(target)}"`);
    } catch (reason) {
      setError(messageOf(reason, "Không chuyển được trạng thái"));
    }
  };

  const uploadSceneImage = async (sceneNumber: number, image: File) => {
    if (!selected) throw new Error("Chưa chọn tập");
    const body = new FormData();
    body.set("image", image);
    setNotice(`Đang tải ảnh scene ${sceneNumber}…`);
    await upload(`episodes/${selected.id}/scenes/${sceneNumber}/image`, body);
    await reloadSelected();
    setNotice(`Đã lưu ảnh scene ${sceneNumber}`);
  };

  const uploadSceneVideo = async (sceneNumber: number, video: File) => {
    if (!selected) throw new Error("Chưa chọn tập");
    const body = new FormData();
    body.set("video", video);
    setNotice(`Đang tải clip scene ${sceneNumber}…`);
    await upload(`episodes/${selected.id}/scenes/${sceneNumber}/video`, body);
    await reloadSelected();
    setNotice(`Đã lưu clip scene ${sceneNumber}`);
  };

  const review = async (decision: "approved" | "changes_requested", note: string) => {
    if (!selected || !reviewGate) return;
    try {
      await request(`episodes/${selected.id}/reviews`, {
        method: "POST",
        body: JSON.stringify({ gate: reviewGate, decision, note }),
      });
      setReviewGate(undefined);
      await reloadSelected();
      setNotice("Đã ghi quyết định duyệt");
    } catch (reason) {
      setError(messageOf(reason, "Không ghi được quyết định"));
    }
  };

  const createProject = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    try {
      await request("projects", {
        method: "POST",
        body: JSON.stringify({ name: form.get("name"), description: form.get("description") }),
      });
      setProjectDialog(false);
      await refresh();
      setNotice("Đã tạo project");
    } catch (reason) {
      setError(messageOf(reason, "Không tạo được project"));
    }
  };

  return (
    <Panel className="desk-shell" ariaLabel="Bàn sản xuất">
      <PanelHead
        eyebrow="Bàn sản xuất"
        title="Hàng đợi và hồ sơ tập"
        actions={
          <>
            <button className="button" onClick={() => void refresh()}>
              Làm mới
            </button>
            <button className="button" onClick={() => setProjectDialog(true)}>
              Project mới
            </button>
          </>
        }
      />
      <p className={`notice ${error ? "error" : ""}`}>{error || notice}</p>
      <div className="layout">
        <aside className="queue" aria-label="Hàng đợi tập">
          <div className="filters" role="group" aria-label="Lọc hàng đợi">
            {filters.map((item) => (
              <button
                key={item.key}
                className={`filter ${filter === item.key ? "active" : ""}`}
                aria-pressed={filter === item.key}
                onClick={() => setFilter(item.key)}
              >
                {item.label}
              </button>
            ))}
          </div>
          <div className="episode-list">
            {queue.map((episode) => (
              <button
                key={episode.id}
                className={`episode ${episode.id === selectedId ? "selected" : ""}`}
                aria-pressed={episode.id === selectedId}
                onClick={() => setSelectedId(episode.id)}
              >
                <i className={`dot ${episode.status.startsWith("awaiting") ? "review" : episode.status === "published" ? "ready" : ""}`} />
                <span>
                  <strong>{episode.title}</strong>
                  <small>{labelFor(episode.status)}</small>
                </span>
                <time>{stamp(episode.updated_at)}</time>
              </button>
            ))}
            {!queue.length ? (
              <EmptyState
                title="Hàng đợi trống ở bộ lọc này"
                reason="Không tập nào khớp bộ lọc đang chọn trong studio.db."
                nextStep="Đổi bộ lọc, hoặc tạo tập mới ở khung phía trên."
              />
            ) : null}
          </div>
        </aside>
        <div className="desk">
          {selected ? (
            <Workspace
              episode={selected}
              details={details[selected.id] ?? { jobs: [], reviews: [] }}
              providers={providers}
              onRun={runJob}
              onReview={setReviewGate}
              onUpload={uploadSceneImage}
              onUploadVideo={uploadSceneVideo}
              onTransition={transitionEpisode}
              onRefresh={reloadSelected}
            />
          ) : (
            <Panel className="block">
              <EmptyState
                title="Chưa có tập nào trong studio.db"
                reason="Cơ sở dữ liệu chưa có tập nào, nên bàn sản xuất không có gì để hiển thị."
                nextStep="Bấm “Bắt đầu” ở khung Tạo tập mới để agent tự chọn truyện và viết kịch bản."
              />
            </Panel>
          )}
        </div>
      </div>
      {projectDialog ? (
        <Modal title="Tạo project" onClose={() => setProjectDialog(false)}>
          <form className="form" onSubmit={createProject}>
            <Field label="Tên project">
              <input required name="name" maxLength={160} />
            </Field>
            <Field label="Mô tả">
              <textarea name="description" maxLength={2000} />
            </Field>
            <div className="action-row">
              <button type="button" className="button" onClick={() => setProjectDialog(false)}>
                Huỷ
              </button>
              <button className="button primary" type="submit">
                Tạo project
              </button>
            </div>
          </form>
        </Modal>
      ) : null}
      {reviewGate ? (
        <Modal title={`Duyệt: ${reviewGate}`} onClose={() => setReviewGate(undefined)}>
          <form
            className="form"
            onSubmit={(event) => {
              event.preventDefault();
              void review("approved", String(new FormData(event.currentTarget).get("note") ?? ""));
            }}
          >
            <Field label="Ghi chú duyệt">
              <textarea required name="note" maxLength={4000} />
            </Field>
            <div className="action-row">
              <button type="button" className="button" onClick={() => setReviewGate(undefined)}>
                Huỷ
              </button>
              <button
                type="button"
                className="button danger"
                onClick={(event) => {
                  const form = event.currentTarget.form;
                  if (form) void review("changes_requested", String(new FormData(form).get("note") ?? ""));
                }}
              >
                Yêu cầu sửa
              </button>
              <button className="button primary" type="submit">
                Duyệt
              </button>
            </div>
          </form>
        </Modal>
      ) : null}
    </Panel>
  );
}

function Workspace({
  episode,
  details,
  providers,
  onRun,
  onReview,
  onUpload,
  onUploadVideo,
  onTransition,
  onRefresh,
}: {
  episode: Episode;
  details: Details;
  providers: Providers;
  onRun: (kind: string) => void;
  onReview: (gate: string) => void;
  onUpload: (sceneNumber: number, image: File) => Promise<void>;
  onUploadVideo: (sceneNumber: number, video: File) => Promise<void>;
  onTransition: (target: string) => void;
  onRefresh: () => Promise<void>;
}) {
  const operation = nextOperation(episode.status);
  const scenes = episode.storyboard ?? [];
  const canUpload = episode.status === "assets_approved";
  const canUploadVideo = episode.status === "assets_ready";
  const canReviseVideo = ["video_ready", "awaiting_final_review"].includes(episode.status);
  const [expanded, setExpanded] = useState(false);
  const [scenePage, setScenePage] = useState(0);
  const pageSize = 12;
  const pageCount = Math.max(1, Math.ceil(scenes.length / pageSize));
  const visibleScenes = scenes.slice(scenePage * pageSize, scenePage * pageSize + pageSize);

  return (
    <>
      <section className="workspace">
        <div className="workspace-title">
          <div>
            <p className="eyebrow">Hồ sơ tập</p>
            <h2>{episode.title}</h2>
            <p>
              {episode.source_url || "Nguồn thủ công"} · cập nhật {stamp(episode.updated_at)} ·{" "}
              {scenes.length} scene
            </p>
          </div>
          <StatusBadge status={episode.status} />
        </div>
        <div className="next-action">
          <div>
            <p>Bước hợp lệ tiếp theo</p>
            <strong>{operation?.label ?? "Không còn bước nào"}</strong>
          </div>
          {operation?.kind ? (
            <button className="button primary" onClick={() => onRun(operation.kind!)}>
              {operation.label}
            </button>
          ) : null}
          {operation?.gate ? (
            <button className="button primary" onClick={() => onReview(operation.gate!)}>
              {operation.label}
            </button>
          ) : null}
        </div>
        <StateStepper episodeId={episode.id} status={episode.status} onTransition={onTransition} />
        <div className="section-grid">
          <section className="panel-inner">
            <p className="eyebrow">Hồ sơ biên tập</p>
            <h3>Nguồn và kịch bản</h3>
            <Field label="Kịch bản cuối">
              <textarea
                readOnly
                value={episode.script_final || episode.script_draft || "Kịch bản do job rewrite sinh ra."}
              />
            </Field>
            <details>
              <summary>Lịch sử duyệt ({details.reviews.length})</summary>
              {details.reviews.length ? (
                details.reviews.map((item, index) => (
                  <p className="log-row" key={`${item.gate}-${index}`}>
                    <strong>
                      {labelFor(item.gate)} — {labelFor(item.decision)}
                    </strong>
                    <small>
                      {item.note || "Không ghi chú"} · {stamp(item.created_at)}
                    </small>
                  </p>
                ))
              ) : (
                <p className="caution">Chưa có lần duyệt nào được ghi.</p>
              )}
            </details>
          </section>
          <aside className="panel-inner">
            <p className="eyebrow">Kiểm tra provider</p>
            <h3>Trạng thái thật</h3>
            <Provider name="LLM" state={providers.llm} />
            <Provider name="Media" state={providers.media} />
            <p className="caution">
              Ảnh và clip do bạn hoặc agent nộp; FFmpeg giữ audio gốc của clip, LLM chọn nhịp cắt cho từng
              scene.
            </p>
          </aside>
        </div>
      </section>

      <section className="panel block">
        <PanelHead
          eyebrow="Sản xuất scene"
          title={
            <>
              Storyboard và media <span className="state">{scenes.length} scene</span>
            </>
          }
          actions={
            scenes.length ? (
              <button className="button" onClick={() => setExpanded((value) => !value)}>
                {expanded ? "Thu gọn" : "Mở rộng"}
              </button>
            ) : null
          }
        />
        {canUpload ? (
          <BatchImageUploader episodeId={episode.id} sceneCount={scenes.length} onUploaded={onRefresh} />
        ) : canUploadVideo ? (
          <BatchVideoUploader episodeId={episode.id} sceneCount={scenes.length} onUploaded={onRefresh} />
        ) : canReviseVideo ? (
          <MediaRevisionButton episodeId={episode.id} onRevised={onRefresh} />
        ) : (
          <p className="caution">
            Bạn là người duyệt: duyệt storyboard để mở khoá tải ảnh scene theo thứ tự.
          </p>
        )}
        {scenes.length ? (
          <>
            <div className="scene-grid">
              {visibleScenes.map((scene) => (
                <SceneCard
                  key={scene.number}
                  scene={scene}
                  canUpload={canUpload}
                  canUploadVideo={canUploadVideo}
                  onUpload={onUpload}
                  onUploadVideo={onUploadVideo}
                  open={expanded}
                />
              ))}
            </div>
            {pageCount > 1 ? (
              <div className="table-pager">
                <button
                  className="button"
                  disabled={scenePage === 0}
                  onClick={() => setScenePage((value) => Math.max(0, value - 1))}
                >
                  Trước
                </button>
                <span>
                  scene {scenePage * pageSize + 1}–{Math.min((scenePage + 1) * pageSize, scenes.length)} /{" "}
                  {scenes.length}
                </span>
                <button
                  className="button"
                  disabled={scenePage >= pageCount - 1}
                  onClick={() => setScenePage((value) => Math.min(pageCount - 1, value + 1))}
                >
                  Sau
                </button>
              </div>
            ) : null}
          </>
        ) : (
          <EmptyState
            title="Chưa có storyboard"
            reason="storyboard_json của tập này trống."
            nextStep="Chạy job “Chia scene” để sinh storyboard trước khi nộp media."
          />
        )}
      </section>

      <section className="panel block">
        <PanelHead eyebrow="Job và phục hồi" title="Lịch sử job" />
        <DataTable
          caption="Lịch sử job của tập"
          rows={details.jobs}
          rowKey={(job) => job.id}
          columns={[
            { key: "kind", label: "Job", render: (job) => labelForJob(job.kind) },
            { key: "status", label: "Trạng thái", render: (job) => <StatusBadge status={job.status} /> },
            {
              key: "progress",
              label: "Tiến độ",
              render: (job) => <Meter value={job.progress ?? 0} label={`Tiến độ ${labelForJob(job.kind)}`} />,
            },
            { key: "created_at", label: "Bắt đầu", render: (job) => stamp(job.created_at) },
            {
              key: "error",
              label: "Lỗi",
              render: (job) => (job.error ? <span className="job-error">{job.error}</span> : "—"),
            },
          ]}
          empty={
            <EmptyState
              title="Chưa có job nào"
              reason="Bảng jobs chưa có bản ghi cho tập này."
              nextStep="Chạy bước tiếp theo ở khung “Bước hợp lệ tiếp theo”."
            />
          }
        />
      </section>
    </>
  );
}

const irreversible = new Set(["published"]);

function confirmIrreversible(target: string): boolean {
  return (
    !irreversible.has(target) ||
    window.confirm(`Chuyển tập sang "${labelFor(target)}"? Bước này không thể hoàn tác.`)
  );
}

function StateStepper({
  episodeId,
  status,
  onTransition,
}: {
  episodeId: string;
  status: string;
  onTransition: (target: string) => void;
}) {
  const current = flowIndex(status);
  const [targets, setTargets] = useState<string[]>(stateTransitions(status));

  useEffect(() => {
    let mounted = true;
    void fetch(apiPath(`episodes/${episodeId}/transitions`))
      .then((response) => (response.ok ? response.json() : Promise.reject(new Error("transitions unavailable"))))
      .then((data: { current: string; targets?: string[] }) => {
        if (mounted && data.current === status) setTargets(Array.isArray(data.targets) ? data.targets : []);
      })
      .catch(() => {
        /* keep the offline fallback table */
      });
    return () => {
      mounted = false;
    };
  }, [episodeId, status]);

  return (
    <section className="panel-inner">
      <p className="eyebrow">Máy trạng thái</p>
      <ol className="stepper">
        {episodeFlow.map((item, index) => {
          const isNow = item === status;
          const isDone = current >= 0 && index < current;
          return (
            <li key={item} className={`step ${isDone ? "done" : ""} ${isNow ? "now" : ""}`}>
              <span aria-hidden="true">{isDone ? "✓" : isNow ? "▶" : "○"}</span>
              {labelFor(item)}
            </li>
          );
        })}
        {status === "failed" ? (
          <li className="step failed-step now">
            <span aria-hidden="true">✕</span>
            {labelFor("failed")}
          </li>
        ) : null}
      </ol>
      {targets.filter((target) => target !== "failed").length ? (
        <div>
          <p className="caution">Can thiệp thủ công — chuyển tập trực tiếp sang:</p>
          <div className="override-row">
            {targets
              .filter((target) => target !== "failed")
              .map((target) => (
                <button
                  key={target}
                  className="button"
                  onClick={() => {
                    if (confirmIrreversible(target)) onTransition(target);
                  }}
                >
                  {labelFor(target)}
                </button>
              ))}
          </div>
        </div>
      ) : (
        <p className="caution">Không có bước chuyển thủ công từ trạng thái này.</p>
      )}
    </section>
  );
}

function BatchImageUploader({
  episodeId,
  sceneCount,
  onUploaded,
}: {
  episodeId: string;
  sceneCount: number;
  onUploaded: () => Promise<void>;
}) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const send = async (files: File[]) => {
    const body = new FormData();
    files.forEach((file) => body.append("images", file));
    setBusy(true);
    setError("");
    try {
      await upload(`episodes/${episodeId}/scene-images`, body);
      await onUploaded();
    } catch (reason) {
      setError(messageOf(reason, "Tải ảnh hàng loạt thất bại"));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="panel-inner">
      <p className="eyebrow">Tải theo thứ tự</p>
      <h4>Tải {sceneCount} ảnh scene trong một lần</h4>
      <p className="caution">
        Đặt tên file kèm số scene, ví dụ scene-001.png hoặc scene_1_image.jpg — API tự ghép vào đúng scene.
      </p>
      <Field label="Chọn ảnh scene" hint={busy ? "Đang tải…" : error}>
        <input
          type="file"
          multiple
          accept="image/png,image/jpeg,image/webp"
          disabled={busy}
          onChange={(event) => {
            const files = Array.from(event.currentTarget.files ?? []);
            if (files.length) void send(files);
          }}
        />
      </Field>
    </section>
  );
}

function BatchVideoUploader({
  episodeId,
  sceneCount,
  onUploaded,
}: {
  episodeId: string;
  sceneCount: number;
  onUploaded: () => Promise<void>;
}) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const send = async (files: File[]) => {
    const body = new FormData();
    files.forEach((file) => body.append("videos", file));
    setBusy(true);
    setError("");
    try {
      await upload(`episodes/${episodeId}/scene-videos`, body);
      await onUploaded();
    } catch (reason) {
      setError(messageOf(reason, "Tải clip hàng loạt thất bại"));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="panel-inner">
      <p className="eyebrow">Tải clip theo thứ tự</p>
      <h4>Tải {sceneCount} clip đã render trong một lần</h4>
      <p className="caution">
        Đặt tên scene-001.mp4 hoặc scene_1_video.mov. LLM đọc độ dài thật của từng clip rồi FFmpeg giữ
        nguyên audio gốc.
      </p>
      <Field label="Chọn clip scene" hint={busy ? "Đang tải…" : error}>
        <input
          type="file"
          multiple
          accept="video/mp4,video/quicktime,video/webm"
          disabled={busy}
          onChange={(event) => {
            const files = Array.from(event.currentTarget.files ?? []);
            if (files.length) void send(files);
          }}
        />
      </Field>
    </section>
  );
}

function MediaRevisionButton({ episodeId, onRevised }: { episodeId: string; onRevised: () => Promise<void> }) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const start = async () => {
    setBusy(true);
    setError("");
    try {
      await request(`episodes/${episodeId}/media-revision`, { method: "POST" });
      await onRevised();
    } catch (reason) {
      setError(messageOf(reason, "Không mở được phiên sửa media"));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="panel-inner">
      <p className="eyebrow">Sửa media</p>
      <h4>Thay clip scene đã nộp</h4>
      <p className="caution">Bản dựng cũ vẫn còn trên đĩa. Mở phiên sửa để tải lại clip và dựng bản mới.</p>
      <button className="button primary" disabled={busy} onClick={() => void start()}>
        Mở phiên sửa media
      </button>
      {error ? <small className="job-error">{error}</small> : null}
    </section>
  );
}

function SceneCard({
  scene,
  canUpload,
  canUploadVideo,
  onUpload,
  onUploadVideo,
  open,
}: {
  scene: Scene;
  canUpload: boolean;
  canUploadVideo: boolean;
  onUpload: (sceneNumber: number, image: File) => Promise<void>;
  onUploadVideo: (sceneNumber: number, video: File) => Promise<void>;
  open: boolean;
}) {
  const isLegacy = (path?: string | null) => path?.startsWith("mock://") ?? false;
  const hasImage = Boolean(scene.asset_path) && !isLegacy(scene.asset_path);
  const hasVideo = Boolean(scene.video_path) && !isLegacy(scene.video_path);
  const tone = toneForStatus(hasVideo || hasImage ? "ready" : "pending");
  return (
    <details className="scene" open={open}>
      <summary>
        <div className="row">
          <h4>Scene {scene.number}</h4>
          <StateBadge tone={tone}>
            {hasVideo ? "đã có clip" : hasImage ? "đã có ảnh" : "chờ ảnh"}
          </StateBadge>
        </div>
      </summary>
      <div className="scene-body">
        <p>{scene.narration}</p>
        <p>
          <strong>Shot:</strong> {scene.shot}
        </p>
        <p>
          <strong>Thời lượng đạo diễn:</strong> {scene.target_duration_seconds ?? "chưa gán"}s
        </p>
        <Field label="Prompt ảnh">
          <textarea readOnly value={scene.prompt ?? "Chưa sinh prompt"} />
        </Field>
        {canUpload ? <SceneUploader sceneNumber={scene.number} onUpload={onUpload} /> : null}
        {canUploadVideo ? <SceneVideoUploader sceneNumber={scene.number} onUploadVideo={onUploadVideo} /> : null}
        {!canUpload && !canUploadVideo ? (
          <p className="caution">Duyệt storyboard trước để mở khoá tải media cho scene này.</p>
        ) : null}
        <Field label="Prompt video">
          <textarea readOnly value={scene.motion_prompt ?? "Sinh tự động sau khi đủ ảnh scene."} />
        </Field>
        <p className="artifact">Ảnh: {hasImage ? scene.asset_path : "chưa nộp"}</p>
        <p className="artifact">Clip: {hasVideo ? scene.video_path : "chưa có"}</p>
      </div>
    </details>
  );
}

function SceneUploader({
  sceneNumber,
  onUpload,
}: {
  sceneNumber: number;
  onUpload: (sceneNumber: number, image: File) => Promise<void>;
}) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <Field label="Tải hoặc thay ảnh scene" hint={busy ? "Đang tải…" : error}>
      <input
        type="file"
        accept="image/png,image/jpeg,image/webp"
        disabled={busy}
        onChange={async (event) => {
          const file = event.currentTarget.files?.[0];
          if (!file) return;
          setBusy(true);
          setError("");
          try {
            await onUpload(sceneNumber, file);
            event.currentTarget.value = "";
          } catch (reason) {
            setError(messageOf(reason, "Tải ảnh thất bại"));
          } finally {
            setBusy(false);
          }
        }}
      />
    </Field>
  );
}

function SceneVideoUploader({
  sceneNumber,
  onUploadVideo,
}: {
  sceneNumber: number;
  onUploadVideo: (sceneNumber: number, video: File) => Promise<void>;
}) {
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <Field label="Tải hoặc thay clip scene" hint={busy ? "Đang tải…" : error}>
      <input
        type="file"
        accept="video/mp4,video/quicktime,video/webm"
        disabled={busy}
        onChange={async (event) => {
          const file = event.currentTarget.files?.[0];
          if (!file) return;
          setBusy(true);
          setError("");
          try {
            await onUploadVideo(sceneNumber, file);
            event.currentTarget.value = "";
          } catch (reason) {
            setError(messageOf(reason, "Tải clip thất bại"));
          } finally {
            setBusy(false);
          }
        }}
      />
    </Field>
  );
}

function Provider({ name, state }: { name: string; state?: { mode?: string; configured?: boolean } }) {
  const ready = state?.configured;
  return (
    <div className="provider">
      <div className="row">
        <strong>{name}</strong>
        <StateBadge tone={ready ? "ok" : "warn"}>{ready ? "đã cấu hình" : "chưa cấu hình"}</StateBadge>
      </div>
      <small>{ready ? state?.mode : "Cần cấu hình"}</small>
    </div>
  );
}
