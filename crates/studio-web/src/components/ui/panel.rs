use gloo_events::EventListener;
use wasm_bindgen::JsCast;
use web_sys::{HtmlElement, KeyboardEvent};
use yew::prelude::*;

#[derive(Properties, PartialEq)]
pub struct PanelProps {
    #[prop_or_default]
    pub children: Children,
    #[prop_or_default]
    pub class_name: String,
    #[prop_or_default]
    pub id: Option<AttrValue>,
    #[prop_or_default]
    pub aria_label: Option<AttrValue>,
}

#[function_component(Panel)]
pub fn panel(props: &PanelProps) -> Html {
    let class = if props.class_name.is_empty() {
        "panel".to_string()
    } else {
        format!("panel {}", props.class_name)
    };
    html! {
        <section class={class} id={props.id.clone()} aria-label={props.aria_label.clone()}>
            { for props.children.iter() }
        </section>
    }
}

#[derive(Properties, PartialEq)]
pub struct PanelHeadProps {
    #[prop_or_default]
    pub eyebrow: Option<AttrValue>,
    pub title: Html,
    #[prop_or_default]
    pub actions: Option<Html>,
    #[prop_or(2)]
    pub level: u8,
}

#[function_component(PanelHead)]
pub fn panel_head(props: &PanelHeadProps) -> Html {
    let heading = match props.level {
        3 => html! { <h3>{ props.title.clone() }</h3> },
        4 => html! { <h4>{ props.title.clone() }</h4> },
        _ => html! { <h2>{ props.title.clone() }</h2> },
    };
    html! {
        <div class="panel-head">
            <div>
                { if let Some(eyebrow) = &props.eyebrow {
                    html! { <p class="eyebrow">{ eyebrow.clone() }</p> }
                } else {
                    html! {}
                }}
                { heading }
            </div>
            { if let Some(actions) = &props.actions {
                html! { <div class="panel-actions">{ actions.clone() }</div> }
            } else {
                html! {}
            }}
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct CardProps {
    #[prop_or_default]
    pub eyebrow: Option<AttrValue>,
    pub title: Html,
    #[prop_or_default]
    pub value: Option<Html>,
    #[prop_or_default]
    pub detail: Option<Html>,
    #[prop_or_default]
    pub actions: Option<Html>,
    #[prop_or_default]
    pub tone: String,
    #[prop_or_else(|| AttrValue::from("section"))]
    pub tag: AttrValue,
}

#[function_component(Card)]
pub fn card(props: &CardProps) -> Html {
    let class = if props.tone.is_empty() {
        "card".to_string()
    } else {
        format!("card {}", props.tone)
    };
    let inner = html! {
        <>
            { if let Some(eyebrow) = &props.eyebrow {
                html! { <p class="eyebrow">{ eyebrow.clone() }</p> }
            } else {
                html! {}
            }}
            <h3>{ props.title.clone() }</h3>
            { if let Some(value) = &props.value {
                html! { <p class="card-value">{ value.clone() }</p> }
            } else {
                html! {}
            }}
            { if let Some(detail) = &props.detail {
                html! { <div class="card-detail">{ detail.clone() }</div> }
            } else {
                html! {}
            }}
            { if let Some(actions) = &props.actions {
                html! { <div class="card-actions">{ actions.clone() }</div> }
            } else {
                html! {}
            }}
        </>
    };
    match props.tag.as_str() {
        "article" => html! { <article class={class}>{ inner }</article> },
        "div" => html! { <div class={class}>{ inner }</div> },
        _ => html! { <section class={class}>{ inner }</section> },
    }
}

#[derive(Properties, PartialEq)]
pub struct FieldProps {
    pub label: AttrValue,
    #[prop_or_default]
    pub hint: Option<Html>,
    #[prop_or_default]
    pub children: Children,
}

#[function_component(Field)]
pub fn field(props: &FieldProps) -> Html {
    html! {
        <label class="field">
            <span>{ props.label.clone() }</span>
            { for props.children.iter() }
            { if let Some(hint) = &props.hint {
                html! { <small>{ hint.clone() }</small> }
            } else {
                html! {}
            }}
        </label>
    }
}

#[derive(Properties, PartialEq)]
pub struct ModalProps {
    pub title: AttrValue,
    pub on_close: Callback<()>,
    #[prop_or_default]
    pub children: Children,
}

const FOCUSABLE_SELECTOR: &str =
    "button, [href], input, select, textarea, [tabindex]:not([tabindex='-1'])";

#[function_component(Modal)]
pub fn modal(props: &ModalProps) -> Html {
    let dialog_ref = use_node_ref();
    let on_close = props.on_close.clone();

    {
        let dialog_ref = dialog_ref.clone();
        let on_close = on_close.clone();
        use_effect_with((), move |()| {
            if let Some(el) = dialog_ref.cast::<HtmlElement>() {
                if let Ok(Some(first)) = el.query_selector("input, textarea, select, button") {
                    if let Ok(target) = first.dyn_into::<HtmlElement>() {
                        let _ = target.focus();
                    }
                }
            }

            let listener = web_sys::window()
                .and_then(|win| win.document())
                .map(|document| {
                    let dialog_ref = dialog_ref.clone();
                    let on_close = on_close.clone();
                    EventListener::new(&document, "keydown", move |event| {
                        let Ok(kb) = event.clone().dyn_into::<KeyboardEvent>() else {
                            return;
                        };
                        if kb.key() == "Escape" {
                            kb.stop_propagation();
                            on_close.emit(());
                            return;
                        }
                        if kb.key() != "Tab" {
                            return;
                        }
                        let Some(container) = dialog_ref.cast::<HtmlElement>() else {
                            return;
                        };
                        let Ok(list) = container.query_selector_all(FOCUSABLE_SELECTOR) else {
                            return;
                        };
                        let len = list.length();
                        if len == 0 {
                            return;
                        }
                        let first = list.item(0).and_then(|n| n.dyn_into::<HtmlElement>().ok());
                        let last = list
                            .item(len - 1)
                            .and_then(|n| n.dyn_into::<HtmlElement>().ok());
                        let active = web_sys::window()
                            .and_then(|w| w.document())
                            .and_then(|d| d.active_element());
                        if kb.shift_key() {
                            if let (Some(f), Some(l), Some(act)) = (&first, &last, &active) {
                                if f.is_same_node(Some(act)) {
                                    kb.prevent_default();
                                    let _ = l.focus();
                                }
                            }
                        } else if let (Some(f), Some(l), Some(act)) = (&first, &last, &active) {
                            if l.is_same_node(Some(act)) {
                                kb.prevent_default();
                                let _ = f.focus();
                            }
                        }
                    })
                });
            move || drop(listener)
        });
    }

    let handle_close = {
        let on_close = props.on_close.clone();
        Callback::from(move |_| on_close.emit(()))
    };

    html! {
        <div class="modal-backdrop">
            <section
                class="modal"
                role="dialog"
                aria-modal="true"
                aria-label={props.title.clone()}
                ref={dialog_ref}
            >
                <div class="row">
                    <h2>{ props.title.clone() }</h2>
                    <button type="button" class="icon" onclick={handle_close} aria-label="Đóng">
                        { "×" }
                    </button>
                </div>
                { for props.children.iter() }
            </section>
        </div>
    }
}
