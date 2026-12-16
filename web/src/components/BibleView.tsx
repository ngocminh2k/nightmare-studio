"use client";

import { useEffect, useState } from "react";

import { messageOf, request, useResource } from "../lib/api";
import { stamp } from "../lib/format";
import type { BiblePayload, Character } from "../lib/types";
import { KeyValue } from "./ui/DataTable";
import { Field, Panel, PanelHead } from "./ui/Panel";
import { EmptyState, ErrorNote, StateBadge } from "./ui/State";

type Project = { id: string; name: string; description: string; episode_count?: number };

const tabs = [
  { key: "world", label: "Thế giới & Lore" },
  { key: "characters", label: "Nhân vật & Sơ đồ quan hệ" },
  { key: "objects", label: "Bối cảnh & Đạo cụ" },
  { key: "art", label: "Art Direction (Mode A + B)" },
] as const;

type TabKey = (typeof tabs)[number]["key"];

function RelationshipGraph({
  characters,
  edges,
}: {
  characters: Character[];
  edges: Array<{ source: string; target: string; relation: string }>;
}) {
  if (!characters.length) return null;
  const cx = 420;
  const cy = 175;
  const rx = 280;
  const ry = 115;

  const protagonist = characters.find((c) => c.is_protagonist) ?? characters[0];
  const others = characters.filter((c) => c.id !== protagonist.id);
  const positions: Record<string, { x: number; y: number; role: string }> = {
    [protagonist.name]: { x: cx, y: cy, role: "protagonist" },
  };
  others.forEach((c, idx) => {
    const angle = (Math.PI * 2 * idx) / Math.max(1, others.length) - Math.PI / 2;
    positions[c.name] = {
      x: cx + Math.cos(angle) * rx,
      y: cy + Math.sin(angle) * ry,
      role: c.is_primary_antagonist ? "antagonist" : "supporting",
    };
  });

  // Deduplicate visual lines cleanly
  const drawn = new Set<string>();
  const validEdges = edges.filter((e) => {
    if (!positions[e.source] || !positions[e.target]) return false;
    const key = [e.source, e.target].sort().join("::");
    if (drawn.has(key)) return false;
    drawn.add(key);
    return true;
  });

  return (
    <div style={{ border: "1px solid var(--line)", borderRadius: "10px", background: "var(--night)", padding: "12px", overflowX: "auto" }}>
      <svg viewBox="0 0 840 350" style={{ width: "100%", height: "auto", maxHeight: "340px", display: "block" }}>
        {validEdges.map((edge, idx) => {
          const a = positions[edge.source];
          const b = positions[edge.target];
          const isAntag = a.role === "antagonist" || b.role === "antagonist";
          return (
            <g key={idx}>
              <line
                x1={a.x}
                y1={a.y}
                x2={b.x}
                y2={b.y}
                stroke={isAntag ? "#df6b63" : "#4b556b"}
                strokeWidth={isAntag ? 2 : 1.4}
                strokeDasharray={isAntag ? "6 4" : undefined}
                opacity={0.85}
              />
            </g>
          );
        })}
        {Object.entries(positions).map(([name, pos]) => {
          const fill =
            pos.role === "protagonist" ? "#d89a48" : pos.role === "antagonist" ? "#df6b63" : "#1b1e26";
          const stroke =
            pos.role === "protagonist" ? "#f2c179" : pos.role === "antagonist" ? "#f0948e" : "#4b556b";
          const textColor = pos.role === "protagonist" ? "#14110c" : "#f1f3f7";
          const label = name.length > 26 ? `${name.slice(0, 24)}…` : name;
          const w = Math.max(136, label.length * 7.6 + 22);
          return (
            <g key={name} transform={`translate(${pos.x}, ${pos.y})`}>
              <rect x={-w / 2} y={-20} width={w} height={40} rx={8} fill={fill} stroke={stroke} strokeWidth={1.6} />
              <text
                textAnchor="middle"
                dominantBaseline="central"
                fill={textColor}
                fontSize="12.5"
                fontWeight={pos.role === "protagonist" ? 700 : 500}
              >
                {label}
              </text>
            </g>
          );
        })}
      </svg>
    </div>
  );
}

/** Bible (`/bible`): live lore editor, character roster + SVG relationship graph, real props/bgs & Art Direction. */
export function BibleView() {
  const projects = useResource<Project[]>("projects", { pollMs: 30_000 });
  const [projectId, setProjectId] = useState("");
  const [tab, setTab] = useState<TabKey>("world");
  const [editingLore, setEditingLore] = useState(false);
  const [loreDraft, setLoreDraft] = useState("");
  const [savingLore, setSavingLore] = useState(false);
  const [saveMsg, setSaveMsg] = useState("");

  useEffect(() => {
    if (projectId) return;
    const list = projects.data ?? [];
    if (!list.length) return;
    const preferred = list.find((p) => p.name.toLowerCase().includes("victor kane")) ?? list[0];
    setProjectId(preferred.id);
  }, [projects.data, projectId]);

  const bible = useResource<BiblePayload>(projectId ? `projects/${projectId}/bible` : null, {
    pollMs: 30_000,
  });
  const data = bible.data;

  const startEditLore = () => {
    setLoreDraft(data?.project.brand_bible ?? "");
    setEditingLore(true);
    setSaveMsg("");
  };

  const saveLore = async () => {
    if (!projectId) return;
    setSavingLore(true);
    setSaveMsg("");
    try {
      await request(`projects/${projectId}/bible`, {
        method: "PATCH",
        body: JSON.stringify({ brand_bible: loreDraft }),
      });
      setEditingLore(false);
      setSaveMsg("Đã lưu Lore vào studio.db.");
      await bible.refresh();
    } catch (reason) {
      setSaveMsg(messageOf(reason, "Không lưu được Lore"));
    } finally {
      setSavingLore(false);
    }
  };

  const locations = data?.environments?.locations ?? [];
  const propsList = data?.environments?.props ?? [];
  const edges = data?.relationships ?? [];

  return (
    <>
      <Panel className="review-toolbar" ariaLabel="Chọn project Bible">
        <label className="field inline">
          <span>Project</span>
          <select value={projectId} onChange={(event) => setProjectId(event.currentTarget.value)}>
            {(projects.data ?? []).map((project) => (
              <option key={project.id} value={project.id}>
                {project.name}
              </option>
            ))}
          </select>
        </label>
        {data ? (
          <div className="row wrap">
            <StateBadge tone="ok">{data.roster.total} nhân vật</StateBadge>
            <StateBadge tone="idle">{edges.length} quan hệ</StateBadge>
            <StateBadge tone="idle">{locations.length} bối cảnh · {propsList.length} đạo cụ</StateBadge>
            <span className="muted" style={{ fontSize: "12px" }}>Cập nhật {stamp(data.project.updated_at)}</span>
          </div>
        ) : null}
      </Panel>

      <ErrorNote message={projects.error || bible.error} />

      <Panel className="block" ariaLabel="Nội dung Channel Bible">
        <div className="workspace-tabs" role="tablist">
          {tabs.map((item) => (
            <button
              key={item.key}
              type="button"
              role="tab"
              aria-selected={tab === item.key}
              className={`workspace-tab ${tab === item.key ? "active" : ""}`}
              onClick={() => setTab(item.key)}
            >
              {item.label}
            </button>
          ))}
        </div>

        {/* TAB 1: WORLD & LORE */}
        {tab === "world" ? (
          <div className="stack">
            <div className="row wrap" style={{ justifyContent: "space-between" }}>
              <div>
                <p className="eyebrow">Lore · Narrative Identity · Continuity</p>
                <h3>{data?.project.name ?? "Đang tải…"}</h3>
              </div>
              <div className="row">
                {saveMsg ? <span className="notice">{saveMsg}</span> : null}
                {!editingLore ? (
                  <button type="button" className="button" onClick={startEditLore}>
                    Chỉnh sửa Lore
                  </button>
                ) : (
                  <>
                    <button type="button" className="button primary" disabled={savingLore} onClick={() => void saveLore()}>
                      {savingLore ? "Đang lưu…" : "Lưu Lore"}
                    </button>
                    <button type="button" className="button" onClick={() => setEditingLore(false)}>
                      Huỷ
                    </button>
                  </>
                )}
              </div>
            </div>
            {editingLore ? (
              <Field label="Nội dung Channel Bible (Markdown)">
                <textarea
                  value={loreDraft}
                  onChange={(e) => setLoreDraft(e.currentTarget.value)}
                  style={{ minHeight: "380px", fontFamily: "var(--font-code)", fontSize: "13px" }}
                />
              </Field>
            ) : data?.project.brand_bible ? (
              <div className="script-reader-box" style={{ height: "420px" }}>
                <pre className="script-prose">{data.project.brand_bible}</pre>
              </div>
            ) : (
              <EmptyState title="Chưa có lore" reason="Chọn project The Victor Kane Chronicles hoặc bấm Chỉnh sửa Lore." />
            )}
          </div>
        ) : null}

        {/* TAB 2: CHARACTERS & RELATIONSHIP MAP */}
        {tab === "characters" ? (
          <div className="stack">
            <p className="eyebrow">Sơ đồ quan hệ nhân vật (Trực quan từ studio.db)</p>
            <RelationshipGraph characters={data?.characters ?? []} edges={edges} />

            {data?.characters.length ? (
              <div className="columns-2" style={{ marginTop: "6px" }}>
                {data.characters.map((character) => {
                  const entries = (data.digest.current ?? []).filter((entry) => entry.character_id === character.id);
                  const rels = edges.filter((e) => e.source === character.name);
                  return (
                    <article key={character.id} className="card">
                      <div className="row wrap" style={{ justifyContent: "space-between" }}>
                        <strong>{character.name}</strong>
                        <StateBadge
                          tone={
                            character.is_protagonist ? "ok" : character.is_primary_antagonist ? "bad" : "idle"
                          }
                        >
                          {character.is_protagonist
                            ? "Protagonist"
                            : character.is_primary_antagonist
                              ? "Phản diện chính"
                              : "Nhân vật phụ"}
                        </StateBadge>
                      </div>
                      <p className="muted" style={{ margin: 0, fontSize: "12.5px" }}>
                        {character.profile || character.appearance || "Chưa có hồ sơ chi tiết."}
                      </p>
                      {rels.length ? (
                        <div>
                          <p className="eyebrow" style={{ marginTop: "4px" }}>Quan hệ ({rels.length})</p>
                          <ul className="evidence-list">
                            {rels.map((r, i) => (
                              <li key={i}>
                                <strong>{r.target}:</strong> {r.relation}
                              </li>
                            ))}
                          </ul>
                        </div>
                      ) : null}
                      {entries.length ? (
                        <div>
                          <p className="eyebrow" style={{ marginTop: "4px" }}>Trí nhớ xuyên tập ({entries.length})</p>
                          <ul className="digest-list">
                            {entries.map((entry) => (
                              <li key={entry.id}>
                                <p><strong>Sự kiện:</strong> {entry.event ?? entry.met}</p>
                                <p><strong>Nguyên nhân:</strong> {entry.cause ?? entry.why}</p>
                                <p><strong>Kết quả:</strong> {entry.outcome}</p>
                                <small className="muted">
                                  Địa điểm: {entry.where ?? entry.where_text ?? "—"} · Scene {(entry.source_scene_numbers ?? []).join(", ")}
                                </small>
                              </li>
                            ))}
                          </ul>
                        </div>
                      ) : null}
                    </article>
                  );
                })}
              </div>
            ) : (
              <EmptyState title="Chưa có nhân vật" reason="Project này chưa có nhân vật nào trong bảng characters." />
            )}
          </div>
        ) : null}

        {/* TAB 3: ENVIRONMENTS & PROPS */}
        {tab === "objects" ? (
          <div className="stack">
            <div>
              <p className="eyebrow">Đạo cụ đặc trưng ({propsList.length})</p>
              {propsList.length ? (
                <div className="qc-grid">
                  {propsList.map((prop) => (
                    <a key={`${prop.episode_id}-${prop.file}`} className="qc-card" href={prop.image_url} target="_blank" rel="noreferrer">
                      <img src={prop.image_url} alt={prop.name} loading="lazy" style={{ objectFit: "contain", background: "#14161b" }} />
                      <span>{prop.name}</span>
                    </a>
                  ))}
                </div>
              ) : (
                <EmptyState title="Chưa có đạo cụ" reason="Chưa có file prop_*.png trong thư mục assets của project." />
              )}
            </div>

            <div>
              <p className="eyebrow">Bối cảnh đã dựng ({locations.length})</p>
              {locations.length ? (
                <div className="qc-grid">
                  {locations.map((loc) => (
                    <a key={`${loc.episode_id}-${loc.file}`} className="qc-card" href={loc.image_url} target="_blank" rel="noreferrer">
                      <img src={loc.image_url} alt={loc.name} loading="lazy" />
                      <span>{loc.name}</span>
                    </a>
                  ))}
                </div>
              ) : (
                <EmptyState title="Chưa có bối cảnh" reason="Chưa có file bg_*.png trong thư mục assets của project." />
              )}
            </div>
          </div>
        ) : null}

        {/* TAB 4: ART DIRECTION (MODE A + MODE B) */}
        {tab === "art" ? (
          <div className="columns-2">
            <article className="card">
              <p className="eyebrow">Mode A · Google Flow (AI Video)</p>
              <h3>Điện ảnh hóa bằng Google Flow / FlowKit</h3>
              <p className="muted" style={{ margin: 0 }}>{data?.art_direction?.mode_a_flow?.summary}</p>
              <KeyValue
                items={[
                  { label: "Model video", value: data?.art_direction?.mode_a_flow?.video_model ?? "—" },
                  { label: "Model ảnh", value: data?.art_direction?.mode_a_flow?.image_model ?? "—" },
                  { label: "Độ phân giải", value: data?.art_direction?.mode_a_flow?.resolution ?? "—" },
                ]}
              />
            </article>

            <article className="card">
              <p className="eyebrow">Mode B · HyperFrames GPU (8-Agent)</p>
              <h3>Gothic Noir Graphic-Novel + Acting Rig</h3>
              <p className="muted" style={{ margin: 0 }}>{data?.art_direction?.mode_b_code?.summary}</p>
              <div className="row wrap">
                {(data?.art_direction?.mode_b_code?.rig_modes ?? []).map((rm) => (
                  <StateBadge key={rm} tone={rm === "uncanny_horror_rig" ? "warn" : "ok"}>{rm}</StateBadge>
                ))}
              </div>
            </article>

            <article className="card">
              <p className="eyebrow">Channel Manager · YouTube Thumbnail DNA</p>
              <h3>Photorealistic Night-Cam Dread (D-125)</h3>
              <pre className="evidence-json">
                {JSON.stringify(data?.art_direction?.thumbnail_style ?? {}, null, 2)}
              </pre>
            </article>

            <article className="card">
              <p className="eyebrow">Narrator Voice · Victor Kane (D-121)</p>
              <h3>Giọng kể ngôi thứ nhất ({data?.art_direction?.narrator_voice?.preset ?? "mrkane"})</h3>
              <KeyValue
                items={[
                  { label: "Voice preset", value: data?.art_direction?.narrator_voice?.preset ?? "mrkane" },
                  { label: "Speed", value: `${data?.art_direction?.narrator_voice?.speed ?? 0.88}` },
                  { label: "Góc nhìn", value: String(data?.art_direction?.narrator_voice?.perspective ?? "first_person") },
                ]}
              />
            </article>
          </div>
        ) : null}
      </Panel>
    </>
  );
}
