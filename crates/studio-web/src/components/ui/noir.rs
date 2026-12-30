//! Shared "Phòng chiếu lúc nửa đêm" primitives (P0). All classes are `ns-*` and live in
//! `styles/noir.css`. Data→UI status dictionary follows `docs/product/UI_REDESIGN_2026.md` §4.

use yew::prelude::*;

fn tone_class(tone: &str) -> Option<&'static str> {
    match tone {
        "ember" => Some("ns-ember"),
        "gold" => Some("ns-gold"),
        "sage" => Some("ns-sage"),
        "violet" => Some("ns-violet"),
        "steel" => Some("ns-steel"),
        "muted" => Some("ns-muted"),
        _ => None,
    }
}

#[derive(Properties, PartialEq)]
pub struct ChipProps {
    #[prop_or_default]
    pub tone: AttrValue,
    #[prop_or_default]
    pub dot: bool,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(Chip)]
pub fn chip(props: &ChipProps) -> Html {
    html! {
        <span class={classes!("ns-chip", tone_class(props.tone.as_str()))}>
            { if props.dot {
                html! { <span class="ns-dot" aria-hidden="true"></span> }
            } else {
                html! {}
            }}
            { for props.children.iter() }
        </span>
    }
}

/// Maps an API status (+ blocked_reason) to (label, tone, dot). Pure, unit-tested.
pub fn status_display(status: &str, blocked_reason: &str) -> (String, &'static str, bool) {
    if blocked_reason.contains("flow_quota_wait") {
        return ("Chờ quota Google Flow".to_string(), "gold", true);
    }
    match status {
        "discovered" => ("Mới nhận".to_string(), "muted", false),
        "script_ready" => ("Đã có lời".to_string(), "steel", false),
        "assets_ready" => ("Chờ ảnh".to_string(), "muted", false),
        "assets_approved" => ("Ảnh xong".to_string(), "muted", false),
        "awaiting_asset_review" => ("Chờ duyệt ảnh".to_string(), "gold", true),
        "audio_ready" => ("Audio xong".to_string(), "sage", false),
        "awaiting_final_review" => ("Chờ bạn duyệt".to_string(), "gold", true),
        "final_approved" => ("Sẵn sàng đóng gói".to_string(), "sage", false),
        "completed" => ("Sẵn sàng đăng".to_string(), "sage", false),
        "published" => ("Đã đăng".to_string(), "sage", false),
        "failed" | "error" => ("Lỗi".to_string(), "ember", true),
        "" => ("Chưa rõ".to_string(), "muted", false),
        other => (other.to_string(), "muted", false),
    }
}

#[derive(Properties, PartialEq)]
pub struct StatusChipProps {
    pub status: AttrValue,
    #[prop_or_default]
    pub blocked_reason: AttrValue,
    #[prop_or_default]
    pub label: Option<AttrValue>,
}

#[function_component(StatusChip)]
pub fn status_chip(props: &StatusChipProps) -> Html {
    let (text, tone, dot) = status_display(props.status.as_str(), props.blocked_reason.as_str());
    let text = props.label.clone().unwrap_or_else(|| AttrValue::from(text));
    html! {
        <Chip tone={AttrValue::from(tone)} dot={dot}>
            { text }
        </Chip>
    }
}

#[derive(Properties, PartialEq)]
pub struct PageHeadProps {
    #[prop_or_default]
    pub eyebrow: Option<AttrValue>,
    pub title: AttrValue,
    #[prop_or_default]
    pub sub: Option<AttrValue>,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(PageHead)]
pub fn page_head(props: &PageHeadProps) -> Html {
    let actions: Vec<Html> = props.children.iter().collect();
    html! {
        <div class="ns-page-head">
            <div>
                { if let Some(eyebrow) = props.eyebrow.clone().filter(|s| !s.is_empty()) {
                    html! { <div class="ns-crumbs">{ eyebrow }</div> }
                } else {
                    html! {}
                }}
                <h1 class="ns-page-title">{ props.title.clone() }</h1>
                { if let Some(sub) = props.sub.clone().filter(|s| !s.is_empty()) {
                    html! { <p class="ns-page-sub">{ sub }</p> }
                } else {
                    html! {}
                }}
            </div>
            { if actions.is_empty() {
                html! {}
            } else {
                html! { <div class="ns-actions ns-head-actions">{ for actions }</div> }
            }}
        </div>
    }
}

#[derive(Clone, PartialEq)]
pub struct SegItem {
    pub label: AttrValue,
    pub count: Option<u64>,
    pub href: AttrValue,
    pub active: bool,
}

#[derive(Properties, PartialEq)]
pub struct SegLinksProps {
    pub items: Vec<SegItem>,
}

#[function_component(SegLinks)]
pub fn seg_links(props: &SegLinksProps) -> Html {
    html! {
        <div class="ns-seg">
            { for props.items.iter().map(|item| html! {
                <a
                    key={item.href.to_string()}
                    href={item.href.clone()}
                    class={classes!(item.active.then_some("ns-on"))}
                    aria-current={item.active.then_some("page")}
                >
                    { item.label.clone() }
                    { if let Some(count) = item.count {
                        html! { <small>{ count }</small> }
                    } else {
                        html! {}
                    }}
                </a>
            })}
        </div>
    }
}

#[function_component(LoadingNote)]
pub fn loading_note() -> Html {
    html! { <p class="ns-loading" role="status">{ "Đang tải…" }</p> }
}

#[derive(Properties, PartialEq)]
pub struct ErrorNoteProps {
    pub message: AttrValue,
}

#[function_component(ErrorNote)]
pub fn error_note(props: &ErrorNoteProps) -> Html {
    if props.message.is_empty() {
        return html! {};
    }
    html! {
        <div class="ns-card ns-error-note" role="alert">{ props.message.clone() }</div>
    }
}

#[derive(Properties, PartialEq)]
pub struct EmptyNoteProps {
    pub title: AttrValue,
    #[prop_or_default]
    pub hint: Option<AttrValue>,
}

#[function_component(EmptyNote)]
pub fn empty_note(props: &EmptyNoteProps) -> Html {
    html! {
        <div class="ns-card ns-card-pad ns-empty">
            <strong>{ props.title.clone() }</strong>
            { if let Some(hint) = props.hint.clone().filter(|s| !s.is_empty()) {
                html! { <p>{ hint }</p> }
            } else {
                html! {}
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_display_covers_every_mapping() {
        let cases = [
            ("discovered", "Mới nhận", "muted", false),
            ("script_ready", "Đã có lời", "steel", false),
            ("assets_ready", "Chờ ảnh", "muted", false),
            ("assets_approved", "Ảnh xong", "muted", false),
            ("awaiting_asset_review", "Chờ duyệt ảnh", "gold", true),
            ("audio_ready", "Audio xong", "sage", false),
            ("awaiting_final_review", "Chờ bạn duyệt", "gold", true),
            ("final_approved", "Sẵn sàng đóng gói", "sage", false),
            ("completed", "Sẵn sàng đăng", "sage", false),
            ("published", "Đã đăng", "sage", false),
            ("failed", "Lỗi", "ember", true),
            ("error", "Lỗi", "ember", true),
        ];
        for (status, label, tone, dot) in cases {
            let (got_label, got_tone, got_dot) = status_display(status, "");
            assert_eq!((got_label.as_str(), got_tone, got_dot), (label, tone, dot), "{status}");
        }
    }

    #[test]
    fn status_display_fallback_and_blocked_reason() {
        assert_eq!(status_display("", ""), ("Chưa rõ".to_string(), "muted", false));
        assert_eq!(
            status_display("weird_status", ""),
            ("weird_status".to_string(), "muted", false)
        );
        assert_eq!(
            status_display("audio_ready", "flow_quota_wait: retry in 5m"),
            ("Chờ quota Google Flow".to_string(), "gold", true)
        );
    }
}
