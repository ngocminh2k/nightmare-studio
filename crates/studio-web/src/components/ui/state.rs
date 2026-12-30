use yew::prelude::*;

use crate::format::{label_for, tone_for_level, tone_for_status, Tone};
use crate::types::Unavailable;

#[derive(Properties, PartialEq)]
pub struct StateBadgeProps {
    #[prop_or(Tone::Idle)]
    pub tone: Tone,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(StateBadge)]
pub fn state_badge(props: &StateBadgeProps) -> Html {
    let class = format!("badge {}", props.tone.class_name());
    html! {
        <span class={class}>
            <span aria-hidden="true">{ props.tone.icon() }</span>
            <span>{ for props.children.iter() }</span>
        </span>
    }
}

#[derive(Properties, PartialEq)]
pub struct StatusBadgeProps {
    pub status: Option<String>,
    #[prop_or_default]
    pub label: Option<String>,
}

#[function_component(StatusBadge)]
pub fn status_badge(props: &StatusBadgeProps) -> Html {
    let tone = tone_for_status(props.status.as_deref());
    let text = props
        .label
        .clone()
        .unwrap_or_else(|| label_for(props.status.as_deref()));
    html! { <StateBadge tone={tone}>{ text }</StateBadge> }
}

#[derive(Properties, PartialEq)]
pub struct LevelBadgeProps {
    pub level: String,
}

#[function_component(LevelBadge)]
pub fn level_badge(props: &LevelBadgeProps) -> Html {
    let tone = tone_for_level(Some(props.level.as_str()));
    html! { <StateBadge tone={tone}>{ props.level.as_str() }</StateBadge> }
}

#[derive(Properties, PartialEq)]
pub struct EmptyStateProps {
    pub title: AttrValue,
    #[prop_or_default]
    pub reason: Option<String>,
    #[prop_or_default]
    pub next_step: Option<String>,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(EmptyState)]
pub fn empty_state(props: &EmptyStateProps) -> Html {
    let body = match props.reason.as_deref().filter(|s| !s.is_empty()) {
        Some(reason) => format!("Chưa có dữ liệu — {reason}"),
        None => "Chưa có dữ liệu.".to_string(),
    };
    html! {
        <div class="empty-state" role="status">
            <p class="eyebrow">{ "Chưa có dữ liệu" }</p>
            <h4>{ props.title.clone() }</h4>
            <p>{ body }</p>
            { if let Some(next) = props.next_step.as_deref().filter(|s| !s.is_empty()) {
                html! { <p class="caution">{ format!("Để có dữ liệu: {next}") }</p> }
            } else {
                html! {}
            }}
            { for props.children.iter() }
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct UnavailableBlockProps {
    pub label: AttrValue,
    #[prop_or_default]
    pub block: Option<Unavailable>,
    #[prop_or_default]
    pub next_step: Option<String>,
}

#[function_component(UnavailableBlock)]
pub fn unavailable_block(props: &UnavailableBlockProps) -> Html {
    let Some(block) = &props.block else {
        return html! {
            <EmptyState
                title={props.label.clone()}
                reason={Some("API không trả về khối dữ liệu này.".to_string())}
            />
        };
    };
    let reason = block
        .detail
        .clone()
        .unwrap_or_else(|| "API báo khối dữ liệu này chưa có nguồn.".to_string());
    let next_step = props.next_step.clone().or_else(|| block.next_step.clone());
    html! {
        <EmptyState
            title={props.label.clone()}
            reason={Some(reason)}
            next_step={next_step}
        />
    }
}

#[derive(Properties, PartialEq)]
pub struct ErrorNoteProps {
    pub message: String,
}

#[function_component(ErrorNote)]
pub fn error_note(props: &ErrorNoteProps) -> Html {
    if props.message.is_empty() {
        return html! {};
    }
    html! {
        <p class="notice error" role="alert">
            { &props.message }
        </p>
    }
}
