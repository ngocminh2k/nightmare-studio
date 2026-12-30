use std::collections::{HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, PI};

use serde::Serialize;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlSelectElement, HtmlTextAreaElement};
use yew::prelude::*;

use crate::api::{patch_json, use_resource};
use crate::components::ui::data_table::{KeyValue, KvItem};
use crate::components::ui::panel::{Field, Panel};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::format::{stamp, Tone};
use crate::types::{BiblePayload, Character, Project, RelationshipEdge};

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabKey {
    World,
    Characters,
    Objects,
    Art,
}

const TABS: &[(TabKey, &str)] = &[
    (TabKey::World, "Thế giới & Lore"),
    (TabKey::Characters, "Nhân vật & Sơ đồ quan hệ"),
    (TabKey::Objects, "Bối cảnh & Đạo cụ"),
    (TabKey::Art, "Art Direction (Mode A + B)"),
];

#[derive(Serialize)]
struct PatchLoreBody<'a> {
    brand_bible: &'a str,
}

#[derive(Clone, Copy)]
struct NodePos {
    x: f64,
    y: f64,
    role: &'static str,
}

#[derive(Properties, PartialEq)]
struct RelationshipGraphProps {
    characters: Vec<Character>,
    edges: Vec<RelationshipEdge>,
}

#[function_component(RelationshipGraph)]
fn relationship_graph(props: &RelationshipGraphProps) -> Html {
    if props.characters.is_empty() {
        return html! {};
    }

    let cx = 420.0_f64;
    let cy = 175.0_f64;
    let rx = 280.0_f64;
    let ry = 115.0_f64;

    let protagonist = props
        .characters
        .iter()
        .find(|c| c.is_protagonist)
        .unwrap_or(&props.characters[0]);
    let others: Vec<&Character> = props
        .characters
        .iter()
        .filter(|c| c.id != protagonist.id)
        .collect();

    let mut positions: HashMap<&str, NodePos> = HashMap::new();
    let mut ordered_nodes: Vec<(&str, NodePos)> = Vec::with_capacity(props.characters.len());

    let protag_pos = NodePos {
        x: cx,
        y: cy,
        role: "protagonist",
    };
    positions.insert(protagonist.name.as_str(), protag_pos);
    ordered_nodes.push((protagonist.name.as_str(), protag_pos));

    let denom = others.len().max(1) as f64;
    for (idx, c) in others.iter().enumerate() {
        let angle = (PI * 2.0 * idx as f64) / denom - FRAC_PI_2;
        let role = if c.is_primary_antagonist {
            "antagonist"
        } else {
            "supporting"
        };
        let pos = NodePos {
            x: cx + angle.cos() * rx,
            y: cy + angle.sin() * ry,
            role,
        };
        if !positions.contains_key(c.name.as_str()) {
            positions.insert(c.name.as_str(), pos);
            ordered_nodes.push((c.name.as_str(), pos));
        }
    }

    // Deduplicate visual lines cleanly using sorted pair keys
    let mut drawn: HashSet<String> = HashSet::new();
    let mut valid_edges: Vec<(NodePos, NodePos, bool)> = Vec::new();
    for edge in &props.edges {
        let (Some(&a), Some(&b)) = (
            positions.get(edge.source.as_str()),
            positions.get(edge.target.as_str()),
        ) else {
            continue;
        };
        let (first, second) = if edge.source <= edge.target {
            (edge.source.as_str(), edge.target.as_str())
        } else {
            (edge.target.as_str(), edge.source.as_str())
        };
        let key = format!("{first}::{second}");
        if !drawn.insert(key) {
            continue;
        }
        let is_antag = a.role == "antagonist" || b.role == "antagonist";
        valid_edges.push((a, b, is_antag));
    }

    html! {
        <div style="border: 1px solid var(--line); border-radius: 10px; background: var(--night); padding: 12px; overflow-x: auto">
            <svg viewBox="0 0 840 350" style="width: 100%; height: auto; max-height: 340px; display: block">
                { for valid_edges.into_iter().enumerate().map(|(idx, (a, b, is_antag))| {
                    let stroke = if is_antag { "#df6b63" } else { "#4b556b" };
                    let stroke_width = if is_antag { "2" } else { "1.4" };
                    let dash = is_antag.then_some("6 4");
                    html! {
                        <g key={idx}>
                            <line
                                x1={a.x.to_string()}
                                y1={a.y.to_string()}
                                x2={b.x.to_string()}
                                y2={b.y.to_string()}
                                stroke={stroke}
                                stroke-width={stroke_width}
                                stroke-dasharray={dash}
                                opacity="0.85"
                            />
                        </g>
                    }
                })}
                { for ordered_nodes.into_iter().map(|(name, pos)| {
                    let (fill, stroke, text_color, font_weight) = match pos.role {
                        "protagonist" => ("#d89a48", "#f2c179", "#14110c", "700"),
                        "antagonist" => ("#df6b63", "#f0948e", "#f1f3f7", "500"),
                        _ => ("#1b1e26", "#4b556b", "#f1f3f7", "500"),
                    };
                    let char_len = name.chars().count();
                    let label = if char_len > 26 {
                        let prefix: String = name.chars().take(24).collect();
                        format!("{prefix}…")
                    } else {
                        name.to_string()
                    };
                    let w = (label.chars().count() as f64 * 7.6 + 22.0).max(136.0);
                    let transform = format!("translate({}, {})", pos.x, pos.y);
                    let rect_x = (-w / 2.0).to_string();
                    html! {
                        <g key={name.to_string()} transform={transform}>
                            <rect
                                x={rect_x}
                                y="-20"
                                width={w.to_string()}
                                height="40"
                                rx="8"
                                fill={fill}
                                stroke={stroke}
                                stroke-width="1.6"
                            />
                            <text
                                text-anchor="middle"
                                dominant-baseline="central"
                                fill={text_color}
                                font-size="12.5"
                                font-weight={font_weight}
                            >
                                { label }
                            </text>
                        </g>
                    }
                })}
            </svg>
        </div>
    }
}

/// Bible (`/bible`): live lore editor, character roster + SVG relationship graph, real props/bgs & Art Direction.
#[function_component(BibleView)]
pub fn bible_view() -> Html {
    let projects = use_resource::<Vec<Project>>(Some("projects".to_string()), Some(30_000));
    let project_id = use_state(String::new);
    let tab = use_state(|| TabKey::World);
    let editing_lore = use_state(|| false);
    let lore_draft = use_state(String::new);
    let saving_lore = use_state(|| false);
    let save_msg = use_state(String::new);

    let project_list = projects.data.as_deref().unwrap_or(&[]);
    let preferred_project_id = project_list
        .iter()
        .find(|p| p.name.to_lowercase().contains("victor kane"))
        .or_else(|| project_list.first())
        .map(|p| p.id.as_str())
        .unwrap_or("");
    let active_project_id = if !project_id.is_empty() {
        (*project_id).clone()
    } else {
        preferred_project_id.to_string()
    };

    let bible_path = if active_project_id.is_empty() {
        None
    } else {
        Some(format!("projects/{active_project_id}/bible"))
    };
    let bible = use_resource::<BiblePayload>(bible_path, Some(30_000));
    let data = bible.data.as_ref();

    let on_select_project = {
        let project_id = project_id.clone();
        Callback::from(move |e: Event| {
            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                project_id.set(sel.value());
            }
        })
    };

    let start_edit_lore = {
        let initial = data
            .map(|d| d.project.brand_bible.clone())
            .unwrap_or_default();
        let lore_draft = lore_draft.clone();
        let editing_lore = editing_lore.clone();
        let save_msg = save_msg.clone();
        Callback::from(move |_: MouseEvent| {
            lore_draft.set(initial.clone());
            editing_lore.set(true);
            save_msg.set(String::new());
        })
    };

    let cancel_edit_lore = {
        let editing_lore = editing_lore.clone();
        Callback::from(move |_: MouseEvent| editing_lore.set(false))
    };

    let on_lore_input = {
        let lore_draft = lore_draft.clone();
        Callback::from(move |e: InputEvent| {
            if let Some(area) = e.target_dyn_into::<HtmlTextAreaElement>() {
                lore_draft.set(area.value());
            }
        })
    };

    let save_lore = {
        let active_project_id = active_project_id.clone();
        let lore_draft = lore_draft.clone();
        let saving_lore = saving_lore.clone();
        let save_msg = save_msg.clone();
        let editing_lore = editing_lore.clone();
        let refresh = bible.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if active_project_id.is_empty() {
                return;
            }
            let pid = active_project_id.clone();
            let draft = (*lore_draft).clone();
            saving_lore.set(true);
            save_msg.set(String::new());
            let saving_lore = saving_lore.clone();
            let save_msg = save_msg.clone();
            let editing_lore = editing_lore.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                let body = PatchLoreBody {
                    brand_bible: &draft,
                };
                match patch_json::<_, Value>(&format!("projects/{pid}/bible"), &body).await {
                    Ok(_) => {
                        editing_lore.set(false);
                        save_msg.set("Đã lưu Lore vào studio.db.".to_string());
                        refresh.emit(());
                    }
                    Err(err) => {
                        save_msg.set(err);
                    }
                }
                saving_lore.set(false);
            });
        })
    };

    let locations = data
        .and_then(|d| d.environments.as_ref())
        .and_then(|e| e.locations.as_deref())
        .unwrap_or(&[]);
    let props_list = data
        .and_then(|d| d.environments.as_ref())
        .and_then(|e| e.props.as_deref())
        .unwrap_or(&[]);
    let edges = data.and_then(|d| d.relationships.as_deref()).unwrap_or(&[]);
    let top_error = if !projects.error.is_empty() {
        projects.error.clone()
    } else {
        bible.error.clone()
    };

    html! {
        <>
            <Panel class_name="review-toolbar" aria_label="Chọn project Bible">
                <label class="field inline">
                    <span>{ "Project" }</span>
                    <select value={active_project_id.clone()} onchange={on_select_project}>
                        { for project_list.iter().map(|project| html! {
                            <option key={project.id.clone()} value={project.id.clone()}>
                                { &project.name }
                            </option>
                        })}
                    </select>
                </label>
                { if let Some(d) = data {
                    html! {
                        <div class="row wrap">
                            <StateBadge tone={Tone::Ok}>{ format!("{} nhân vật", d.roster.total) }</StateBadge>
                            <StateBadge tone={Tone::Idle}>{ format!("{} quan hệ", edges.len()) }</StateBadge>
                            <StateBadge tone={Tone::Idle}>
                                { format!("{} bối cảnh · {} đạo cụ", locations.len(), props_list.len()) }
                            </StateBadge>
                            <span class="muted" style="font-size: 12px">
                                { format!("Cập nhật {}", stamp(Some(&d.project.updated_at))) }
                            </span>
                        </div>
                    }
                } else {
                    html! {}
                }}
            </Panel>

            <ErrorNote message={top_error} />

            <Panel class_name="block" aria_label="Nội dung Channel Bible">
                <div class="workspace-tabs" role="tablist">
                    { for TABS.iter().map(|(key, label)| {
                        let active = *tab == *key;
                        let target = *key;
                        let tab_handle = tab.clone();
                        let onclick = Callback::from(move |_: MouseEvent| tab_handle.set(target));
                        html! {
                            <button
                                key={*label}
                                type="button"
                                role="tab"
                                aria-selected={if active { "true" } else { "false" }}
                                class={if active { "workspace-tab active" } else { "workspace-tab" }}
                                onclick={onclick}
                            >
                                { *label }
                            </button>
                        }
                    })}
                </div>

                { match *tab {
                    TabKey::World => html! {
                        <div class="stack">
                            <div class="row wrap" style="justify-content: space-between">
                                <div>
                                    <p class="eyebrow">{ "Lore · Narrative Identity · Continuity" }</p>
                                    <h3>{ data.map(|d| d.project.name.as_str()).unwrap_or("Đang tải…") }</h3>
                                </div>
                                <div class="row">
                                    { if !save_msg.is_empty() {
                                        html! { <span class="notice">{ (*save_msg).clone() }</span> }
                                    } else {
                                        html! {}
                                    }}
                                    { if !*editing_lore {
                                        html! {
                                            <button type="button" class="button" onclick={start_edit_lore}>
                                                { "Chỉnh sửa Lore" }
                                            </button>
                                        }
                                    } else {
                                        html! {
                                            <>
                                                <button
                                                    type="button"
                                                    class="button primary"
                                                    disabled={*saving_lore}
                                                    onclick={save_lore}
                                                >
                                                    { if *saving_lore { "Đang lưu…" } else { "Lưu Lore" } }
                                                </button>
                                                <button type="button" class="button" onclick={cancel_edit_lore}>
                                                    { "Huỷ" }
                                                </button>
                                            </>
                                        }
                                    }}
                                </div>
                            </div>
                            { if *editing_lore {
                                html! {
                                    <Field label="Nội dung Channel Bible (Markdown)">
                                        <textarea
                                            value={(*lore_draft).clone()}
                                            oninput={on_lore_input}
                                            style="min-height: 380px; font-family: var(--font-code); font-size: 13px"
                                        />
                                    </Field>
                                }
                            } else if let Some(bible_text) = data.map(|d| d.project.brand_bible.as_str()).filter(|s| !s.is_empty()) {
                                html! {
                                    <div class="script-reader-box" style="height: 420px">
                                        <pre class="script-prose">{ bible_text }</pre>
                                    </div>
                                }
                            } else {
                                html! {
                                    <EmptyState
                                        title="Chưa có lore"
                                        reason={Some("Chọn project The Victor Kane Chronicles hoặc bấm Chỉnh sửa Lore.".to_string())}
                                    />
                                }
                            }}
                        </div>
                    },
                    TabKey::Characters => {
                        let characters = data.map(|d| d.characters.as_slice()).unwrap_or(&[]);
                        let digest_current = data.map(|d| d.digest.current.as_slice()).unwrap_or(&[]);
                        html! {
                            <div class="stack">
                                <p class="eyebrow">{ "Sơ đồ quan hệ nhân vật (Trực quan từ studio.db)" }</p>
                                <RelationshipGraph characters={characters.to_vec()} edges={edges.to_vec()} />

                                { if !characters.is_empty() {
                                    html! {
                                        <div class="columns-2" style="margin-top: 6px">
                                            { for characters.iter().map(|ch| {
                                                let entries: Vec<_> = digest_current
                                                    .iter()
                                                    .filter(|e| e.character_id == ch.id)
                                                    .collect();
                                                let rels: Vec<_> = edges
                                                    .iter()
                                                    .filter(|e| e.source == ch.name)
                                                    .collect();
                                                let (badge_tone, badge_label) = if ch.is_protagonist {
                                                    (Tone::Ok, "Protagonist")
                                                } else if ch.is_primary_antagonist {
                                                    (Tone::Bad, "Phản diện chính")
                                                } else {
                                                    (Tone::Idle, "Nhân vật phụ")
                                                };
                                                let bio = ch.profile.as_deref()
                                                    .filter(|s| !s.is_empty())
                                                    .or(ch.appearance.as_deref().filter(|s| !s.is_empty()))
                                                    .unwrap_or("Chưa có hồ sơ chi tiết.");
                                                html! {
                                                    <article key={ch.id.clone()} class="card">
                                                        <div class="row wrap" style="justify-content: space-between">
                                                            <strong>{ &ch.name }</strong>
                                                            <StateBadge tone={badge_tone}>{ badge_label }</StateBadge>
                                                        </div>
                                                        <p class="muted" style="margin: 0; font-size: 12.5px">{ bio }</p>
                                                        { if !rels.is_empty() {
                                                            html! {
                                                                <div>
                                                                    <p class="eyebrow" style="margin-top: 4px">
                                                                        { format!("Quan hệ ({})", rels.len()) }
                                                                    </p>
                                                                    <ul class="evidence-list">
                                                                        { for rels.into_iter().enumerate().map(|(idx, r)| html! {
                                                                            <li key={idx}>
                                                                                <strong>{ format!("{}: ", r.target) }</strong>
                                                                                { &r.relation }
                                                                            </li>
                                                                        })}
                                                                    </ul>
                                                                </div>
                                                            }
                                                        } else {
                                                            html! {}
                                                        }}
                                                        { if !entries.is_empty() {
                                                            html! {
                                                                <div>
                                                                    <p class="eyebrow" style="margin-top: 4px">
                                                                        { format!("Trí nhớ xuyên tập ({})", entries.len()) }
                                                                    </p>
                                                                    <ul class="digest-list">
                                                                        { for entries.into_iter().map(|entry| {
                                                                            let ev_text = entry.event.as_deref().or(entry.met.as_deref()).unwrap_or("");
                                                                            let cause_text = entry.cause.as_deref().or(entry.why.as_deref()).unwrap_or("");
                                                                            let outcome_text = entry.outcome.as_deref().unwrap_or("");
                                                                            let where_text = entry.where_place.as_deref().or(entry.where_text.as_deref()).unwrap_or("—");
                                                                            let scenes = entry
                                                                                .source_scene_numbers
                                                                                .as_ref()
                                                                                .map(|v| v.iter().map(i64::to_string).collect::<Vec<_>>().join(", "))
                                                                                .unwrap_or_default();
                                                                            html! {
                                                                                <li key={entry.id.clone()}>
                                                                                    <p><strong>{ "Sự kiện: " }</strong>{ ev_text }</p>
                                                                                    <p><strong>{ "Nguyên nhân: " }</strong>{ cause_text }</p>
                                                                                    <p><strong>{ "Kết quả: " }</strong>{ outcome_text }</p>
                                                                                    <small class="muted">
                                                                                        { format!("Địa điểm: {where_text} · Scene {scenes}") }
                                                                                    </small>
                                                                                </li>
                                                                            }
                                                                        })}
                                                                    </ul>
                                                                </div>
                                                            }
                                                        } else {
                                                            html! {}
                                                        }}
                                                    </article>
                                                }
                                            })}
                                        </div>
                                    }
                                } else {
                                    html! {
                                        <EmptyState
                                            title="Chưa có nhân vật"
                                            reason={Some("Project này chưa có nhân vật nào trong bảng characters.".to_string())}
                                        />
                                    }
                                }}
                            </div>
                        }
                    }
                    TabKey::Objects => html! {
                        <div class="stack">
                            <div>
                                <p class="eyebrow">{ format!("Đạo cụ đặc trưng ({})", props_list.len()) }</p>
                                { if !props_list.is_empty() {
                                    html! {
                                        <div class="qc-grid">
                                            { for props_list.iter().map(|prop| html! {
                                                <a
                                                    key={format!("{}-{}", prop.episode_id, prop.file)}
                                                    class="qc-card"
                                                    href={prop.image_url.clone()}
                                                    target="_blank"
                                                    rel="noreferrer"
                                                >
                                                    <img
                                                        src={prop.image_url.clone()}
                                                        alt={prop.name.clone()}
                                                        loading="lazy"
                                                        style="object-fit: contain; background: #14161b"
                                                    />
                                                    <span>{ &prop.name }</span>
                                                </a>
                                            })}
                                        </div>
                                    }
                                } else {
                                    html! {
                                        <EmptyState
                                            title="Chưa có đạo cụ"
                                            reason={Some("Chưa có file prop_*.png trong thư mục assets của project.".to_string())}
                                        />
                                    }
                                }}
                            </div>

                            <div>
                                <p class="eyebrow">{ format!("Bối cảnh đã dựng ({})", locations.len()) }</p>
                                { if !locations.is_empty() {
                                    html! {
                                        <div class="qc-grid">
                                            { for locations.iter().map(|loc| html! {
                                                <a
                                                    key={format!("{}-{}", loc.episode_id, loc.file)}
                                                    class="qc-card"
                                                    href={loc.image_url.clone()}
                                                    target="_blank"
                                                    rel="noreferrer"
                                                >
                                                    <img src={loc.image_url.clone()} alt={loc.name.clone()} loading="lazy" />
                                                    <span>{ &loc.name }</span>
                                                </a>
                                            })}
                                        </div>
                                    }
                                } else {
                                    html! {
                                        <EmptyState
                                            title="Chưa có bối cảnh"
                                            reason={Some("Chưa có file bg_*.png trong thư mục assets của project.".to_string())}
                                        />
                                    }
                                }}
                            </div>
                        </div>
                    },
                    TabKey::Art => {
                        let art = data.and_then(|d| d.art_direction.as_ref());
                        let mode_a = art.and_then(|a| a.mode_a_flow.as_ref());
                        let mode_b = art.and_then(|a| a.mode_b_code.as_ref());
                        let thumb_json = art
                            .and_then(|a| a.thumbnail_style.as_ref())
                            .and_then(|m| serde_json::to_string_pretty(m).ok())
                            .unwrap_or_else(|| "{}".to_string());
                        let voice = art.and_then(|a| a.narrator_voice.as_ref());
                        let preset = voice
                            .map(|v| v.preset.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("mrkane");
                        let speed = voice.map(|v| v.speed).unwrap_or(0.88);
                        let perspective = voice
                            .map(|v| v.perspective.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("first_person");
                        html! {
                            <div class="columns-2">
                                <article class="card">
                                    <p class="eyebrow">{ "Mode A · Google Flow (AI Video)" }</p>
                                    <h3>{ "Điện ảnh hóa bằng muse2api (Meta Muse + Flow bridge)" }</h3>
                                    <p class="muted" style="margin: 0">
                                        { mode_a.map(|m| m.summary.as_str()).unwrap_or("") }
                                    </p>
                                    <KeyValue items={vec![
                                        KvItem {
                                            label: "Model video".to_string(),
                                            value: html! { { mode_a.map(|m| m.video_model.as_str()).filter(|s| !s.is_empty()).unwrap_or("—") } },
                                        },
                                        KvItem {
                                            label: "Model ảnh".to_string(),
                                            value: html! { { mode_a.map(|m| m.image_model.as_str()).filter(|s| !s.is_empty()).unwrap_or("—") } },
                                        },
                                        KvItem {
                                            label: "Độ phân giải".to_string(),
                                            value: html! { { mode_a.map(|m| m.resolution.as_str()).filter(|s| !s.is_empty()).unwrap_or("—") } },
                                        },
                                    ]} />
                                </article>

                                <article class="card">
                                    <p class="eyebrow">{ "Mode B · HyperFrames GPU (8-Agent)" }</p>
                                    <h3>{ "Gothic Noir Graphic-Novel + Acting Rig" }</h3>
                                    <p class="muted" style="margin: 0">
                                        { mode_b.map(|m| m.summary.as_str()).unwrap_or("") }
                                    </p>
                                    <div class="row wrap">
                                        { for mode_b.map(|m| m.rig_modes.as_slice()).unwrap_or(&[]).iter().map(|rm| html! {
                                            <StateBadge
                                                key={rm.clone()}
                                                tone={if rm == "uncanny_horror_rig" { Tone::Warn } else { Tone::Ok }}
                                            >
                                                { rm.as_str() }
                                            </StateBadge>
                                        })}
                                    </div>
                                </article>

                                <article class="card">
                                    <p class="eyebrow">{ "Channel Manager · YouTube Thumbnail DNA" }</p>
                                    <h3>{ "Photorealistic Night-Cam Dread (D-125)" }</h3>
                                    <pre class="evidence-json">{ thumb_json }</pre>
                                </article>

                                <article class="card">
                                    <p class="eyebrow">{ "Narrator Voice · Victor Kane (D-121)" }</p>
                                    <h3>{ format!("Giọng kể ngôi thứ nhất ({preset})") }</h3>
                                    <KeyValue items={vec![
                                        KvItem { label: "Voice preset".to_string(), value: html! { { preset } } },
                                        KvItem { label: "Speed".to_string(), value: html! { { format!("{speed}") } } },
                                        KvItem { label: "Góc nhìn".to_string(), value: html! { { perspective } } },
                                    ]} />
                                </article>
                            </div>
                        }
                    }
                }}
            </Panel>
        </>
    }
}
