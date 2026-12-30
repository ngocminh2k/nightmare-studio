use yew::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    End,
}

#[derive(Clone, PartialEq)]
pub struct Column<T: Clone + PartialEq + 'static> {
    pub key: &'static str,
    pub label: &'static str,
    pub align: Align,
    pub render: Callback<T, Html>,
}

#[derive(Properties, PartialEq)]
pub struct DataTableProps<T: Clone + PartialEq + 'static> {
    pub caption: AttrValue,
    pub columns: Vec<Column<T>>,
    pub rows: Vec<T>,
    pub row_key: Callback<T, String>,
    pub empty: Html,
    #[prop_or(15)]
    pub page_size: usize,
}

#[function_component(DataTable)]
pub fn data_table<T: Clone + PartialEq + 'static>(props: &DataTableProps<T>) -> Html {
    let page = use_state(|| 0usize);
    let page_size = props.page_size.max(1);
    let total = props.rows.len();

    if total == 0 {
        return props.empty.clone();
    }

    let page_count = (total + page_size - 1) / page_size;
    let safe_page = (*page).min(page_count.saturating_sub(1));
    let start = safe_page * page_size;
    let end = (start + page_size).min(total);
    let visible = &props.rows[start..end];

    let on_prev = {
        let page = page.clone();
        Callback::from(move |_| page.set(safe_page.saturating_sub(1)))
    };
    let on_next = {
        let page = page.clone();
        let max_idx = page_count.saturating_sub(1);
        Callback::from(move |_| page.set((safe_page + 1).min(max_idx)))
    };

    html! {
        <div class="table-wrap">
            <table class="table">
                <caption class="visually-hidden">{ props.caption.clone() }</caption>
                <thead>
                    <tr>
                        { for props.columns.iter().map(|col| {
                            let cls = (col.align == Align::End).then_some("end");
                            html! { <th key={col.key} scope="col" class={cls}>{ col.label }</th> }
                        })}
                    </tr>
                </thead>
                <tbody>
                    { for visible.iter().map(|row| {
                        let rk = props.row_key.emit(row.clone());
                        html! {
                            <tr key={rk}>
                                { for props.columns.iter().map(|col| {
                                    let cls = (col.align == Align::End).then_some("end");
                                    html! { <td key={col.key} class={cls}>{ col.render.emit(row.clone()) }</td> }
                                })}
                            </tr>
                        }
                    })}
                </tbody>
            </table>
            { if page_count > 1 {
                html! {
                    <div class="table-pager">
                        <button type="button" class="button" onclick={on_prev} disabled={safe_page == 0}>
                            { "Trước" }
                        </button>
                        <span>{ format!("{}–{} / {}", start + 1, end, total) }</span>
                        <button
                            type="button"
                            class="button"
                            onclick={on_next}
                            disabled={safe_page >= page_count.saturating_sub(1)}
                        >
                            { "Sau" }
                        </button>
                    </div>
                }
            } else {
                html! {}
            }}
        </div>
    }
}

#[derive(Properties, PartialEq)]
pub struct MeterProps {
    pub value: f64,
    #[prop_or_else(|| AttrValue::from("Tiến độ"))]
    pub label: AttrValue,
}

#[function_component(Meter)]
pub fn meter(props: &MeterProps) -> Html {
    let safe = if props.value.is_nan() {
        0
    } else {
        props.value.round().clamp(0.0, 100.0) as i32
    };
    let width = format!("width: {safe}%");
    html! {
        <div class="meter">
            <div
                class="meter-track"
                role="progressbar"
                aria-valuenow={safe.to_string()}
                aria-valuemin="0"
                aria-valuemax="100"
                aria-label={props.label.clone()}
            >
                <div class="meter-fill" style={width} />
            </div>
            <span class="meter-value">{ format!("{safe}%") }</span>
        </div>
    }
}

#[derive(Clone, PartialEq)]
pub struct KvItem {
    pub label: String,
    pub value: Html,
}

#[derive(Properties, PartialEq)]
pub struct KeyValueProps {
    pub items: Vec<KvItem>,
}

#[function_component(KeyValue)]
pub fn key_value(props: &KeyValueProps) -> Html {
    html! {
        <dl class="kv">
            { for props.items.iter().map(|item| html! {
                <div key={item.label.clone()}>
                    <dt>{ &item.label }</dt>
                    <dd>{ item.value.clone() }</dd>
                </div>
            })}
        </dl>
    }
}
