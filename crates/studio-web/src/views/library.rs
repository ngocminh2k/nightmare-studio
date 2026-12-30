use yew::prelude::*;

use crate::api::use_resource;
use crate::components::app_shell::AppLink;
use crate::components::ui::panel::{Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge, StatusBadge};
use crate::format::{stamp, Tone};
use crate::routes::Route;
use crate::types::LibraryPayload;

/// Library (`/library`): real rendered episodes, Horror BGM player, and Mode B templates.
#[function_component(LibraryView)]
pub fn library_view() -> Html {
    let library = use_resource::<LibraryPayload>(Some("library".to_string()), Some(30_000));
    let data = library.data.as_ref();
    let episodes = data
        .and_then(|d| d.rendered_episodes.as_deref())
        .unwrap_or(&[]);
    let tracks = data.and_then(|d| d.music_tracks.as_deref()).unwrap_or(&[]);
    let templates = data.and_then(|d| d.templates.as_deref()).unwrap_or(&[]);
    let action_count = templates.iter().filter(|t| t.is_action).count();

    html! {
        <>
            <ErrorNote message={library.error.clone()} />

            <Panel class_name="block" aria_label="Tập đã xuất bản">
                <PanelHead
                    eyebrow="Rendered Masters"
                    title={html! { { format!("Kho tập đã render ({})", episodes.len()) } }}
                />
                { if !episodes.is_empty() {
                    html! {
                        <div style="display: grid; grid-template-columns: repeat(auto-fill, minmax(320px, 1fr)); gap: 1rem">
                            { for episodes.iter().map(|ep| {
                                let scene_text = ep
                                    .scene_count
                                    .filter(|&n| n > 0)
                                    .map(|n| format!("{n} scene"))
                                    .unwrap_or_else(|| "—".to_string());
                                let duration_text = ep
                                    .duration_seconds
                                    .filter(|&d| d > 0.0)
                                    .map(|d| format!(" · {:.1} phút", d / 60.0))
                                    .unwrap_or_default();
                                let watch_url = ep
                                    .youtube
                                    .as_ref()
                                    .and_then(|y| y.watch_url.as_deref())
                                    .filter(|s| !s.is_empty());
                                html! {
                                    <article
                                        key={ep.id.clone()}
                                        style="border: 1px solid var(--line, rgba(255,255,255,0.12)); border-radius: 10px; overflow: hidden; background: rgba(255,255,255,0.02); display: flex; flex-direction: column"
                                    >
                                        { if let Some(thumb) = ep.thumbnail_url.as_deref().filter(|s| !s.is_empty()) {
                                            html! {
                                                <img
                                                    src={thumb.to_string()}
                                                    alt={ep.title.clone()}
                                                    style="width: 100%; aspect-ratio: 16/9; object-fit: cover; display: block"
                                                />
                                            }
                                        } else {
                                            html! {}
                                        }}
                                        <div style="padding: 0.85rem; display: flex; flex-direction: column; gap: 0.5rem">
                                            <div class="row wrap" style="justify-content: space-between">
                                                <StatusBadge status={Some(ep.status.clone())} />
                                                { if let Some(sz) = ep.size_mb.filter(|&s| s > 0.0) {
                                                    html! { <span class="muted">{ format!("{sz} MB") }</span> }
                                                } else {
                                                    html! {}
                                                }}
                                            </div>
                                            <strong style="line-height: 1.35">{ &ep.title }</strong>
                                            <div class="muted" style="font-size: 0.85rem">
                                                { format!(
                                                    "{scene_text}{duration_text} · {} ảnh QC · {}",
                                                    ep.qc_frames.len(),
                                                    stamp(Some(&ep.updated_at))
                                                )}
                                            </div>
                                            <div class="row wrap" style="gap: 0.5rem; margin-top: 0.25rem">
                                                <AppLink
                                                    class="button primary"
                                                    route={Route::Review}
                                                    episode={Some(ep.id.clone())}
                                                >
                                                    { "Mở xem & Hậu kiểm" }
                                                </AppLink>
                                                { if let Some(url) = watch_url {
                                                    html! {
                                                        <a class="button" href={url.to_string()} target="_blank" rel="noreferrer">
                                                            { "YouTube ↗" }
                                                        </a>
                                                    }
                                                } else {
                                                    html! {}
                                                }}
                                            </div>
                                        </div>
                                    </article>
                                }
                            })}
                        </div>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Chưa có video master"
                            reason={Some("Thư mục data/outputs/ chưa có file final_master_with_voiceover.mp4.".to_string())}
                        />
                    }
                }}
            </Panel>

            <div class="columns-2">
                <Panel class_name="block" aria_label="Nhạc nền kinh dị">
                    <PanelHead
                        eyebrow="Horror BGM (D-126)"
                        title={html! { { format!("Kho nhạc nền tái dùng ({})", tracks.len()) } }}
                        level={3}
                    />
                    <p class="muted" style="margin-bottom: 0.75rem; font-size: 0.88rem">
                        { "Thả file `.mp3`/`.wav` tạo từ Google Flow Music vào " }
                        <code>{ "data/assets/music/" }</code>
                        { " — pipeline tự trộn auto-ducking dưới giọng Victor Kane." }
                    </p>
                    { if !tracks.is_empty() {
                        html! {
                            <ul class="queue-list">
                                { for tracks.iter().map(|track| html! {
                                    <li
                                        key={track.name.clone()}
                                        style="flex-direction: column; align-items: stretch; gap: 0.45rem"
                                    >
                                        <div class="row" style="justify-content: space-between">
                                            <strong>{ &track.name }</strong>
                                            <span class="muted">{ format!("{} KB", track.size_kb) }</span>
                                        </div>
                                        <audio
                                            controls={true}
                                            preload="none"
                                            src={track.audio_url.clone()}
                                            style="width: 100%; height: 34px"
                                        />
                                    </li>
                                })}
                            </ul>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Kho nhạc đang trống"
                                reason={Some("Chưa có file âm thanh trong data/assets/music/.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Mode B Templates">
                    <PanelHead
                        eyebrow="HyperFrames Mode B (D-128)"
                        title={html! { { format!("{} template ({action_count} hành động)", templates.len()) } }}
                        level={3}
                    />
                    <ul class="queue-list" style="max-height: 420px; overflow-y: auto">
                        { for templates.iter().map(|tpl| {
                            let assets_text = if tpl.asset_placeholders.is_empty() {
                                "chỉ biến CSS".to_string()
                            } else {
                                tpl.asset_placeholders.join(", ")
                            };
                            html! {
                                <li
                                    key={tpl.template.clone()}
                                    style="flex-direction: column; align-items: flex-start; gap: 0.25rem"
                                >
                                    <div class="row wrap" style="gap: 0.5rem">
                                        <code>{ &tpl.template }</code>
                                        <StateBadge tone={if tpl.is_action { Tone::Ok } else { Tone::Idle }}>
                                            { if tpl.is_action { "Action" } else { "Core" } }
                                        </StateBadge>
                                    </div>
                                    <span class="muted" style="font-size: 0.82rem">
                                        { format!("Assets: {assets_text}") }
                                    </span>
                                </li>
                            }
                        })}
                    </ul>
                </Panel>
            </div>
        </>
    }
}
