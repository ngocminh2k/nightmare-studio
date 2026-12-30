//! Mode B HyperFrames HTML/CSS template contract validator (D-73, D-76, D-94, D-95).
//!
//! Pure-Rust port of `app/mode_b_contract.py` with byte-accurate HTML tag spans reused
//! by `crate::mode_b::build_composition`.

use crate::error::MediaError;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// The four mandatory conditions of the Mode B template contract (D-95).
pub const REQUIRED_FIELDS: [&str; 4] = [
    "root composition element has data-composition-id + data-width + data-height",
    "template has at least one 'background' layer",
    "template has at least one 'character' layer",
    "every timed layer has data-start + data-duration + a CSS z-index",
];

/// The seven optional capabilities of the Mode B template contract (D-95).
pub const OPTIONAL_FIELDS: [&str; 7] = [
    "foreground",
    "camera",
    "transition",
    "motion",
    "fx",
    "audio",
    "variables",
];

/// Layer identities required by the studio (D-76, D-95).
pub const REQUIRED_LAYERS: [&str; 2] = ["background", "character"];

const LAYER_ATTRIBUTE: &str = "data-layer";
const LAYER_CLASS_PREFIX: &str = "layer-";
const CLIP_CLASS: &str = "clip";

const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Summary of one timed layer extracted from a Mode B HTML template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerInfo {
    pub name: String,
    pub layer: String,
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub z_index: Option<i64>,
    pub has_clip_class: bool,
    pub track_index: Option<String>,
}

// ---------------------------------------------------------------------------
// Internal HTML parser with exact UTF-8 byte spans
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Element {
    pub tag: String,
    pub attrs: HashMap<String, String>,
    pub raw_attrs: Vec<(String, Option<String>)>,
    pub span_start: usize,
    pub span_end: usize,
    pub self_closing: bool,
    pub index: usize,
    pub parent: Option<usize>,
}

impl Element {
    pub fn classes(&self) -> Vec<&str> {
        self.attrs
            .get("class")
            .map(|c| c.split_whitespace().collect())
            .unwrap_or_default()
    }

    pub fn element_id(&self) -> &str {
        self.attrs.get("id").map(|s| s.trim()).unwrap_or("")
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        let id = self.element_id();
        if !id.is_empty() {
            parts.push(format!("#{id}"));
        }
        let layer = layer_identity(self);
        if !layer.is_empty() {
            parts.push(format!("{LAYER_ATTRIBUTE}=\"{layer}\""));
        }
        if parts.is_empty() {
            parts.push(format!("<{}>", self.tag));
        }
        parts.join(" ")
    }
}

pub(crate) struct ParsedHtml {
    pub elements: Vec<Element>,
    pub style_blocks: Vec<String>,
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                "nbsp" => Some("\u{00a0}".to_string()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(&ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn find_raw_end_tag(html: &str, from: usize, tag_name: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let target = tag_name.as_bytes();
    let mut i = from;
    while i + 2 + target.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let start = i + 2;
            let end = start + target.len();
            if bytes[start..end].eq_ignore_ascii_case(target) {
                if end == bytes.len()
                    || matches!(bytes[end], b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
                {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_start_tag_attrs(src: &str) -> (Vec<(String, Option<String>)>, HashMap<String, String>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut raw_attrs = Vec::new();
    let mut map = HashMap::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let raw_name = src[name_start..i].to_string();
        let lower_name = raw_name.to_ascii_lowercase();

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value_opt = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                Some(String::new())
            } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let val = decode_html_entities(&src[v_start..i]);
                if i < len {
                    i += 1;
                }
                Some(val)
            } else {
                let v_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                Some(decode_html_entities(&src[v_start..i]))
            }
        } else {
            None
        };

        let val_for_map = value_opt.clone().unwrap_or_default();
        raw_attrs.push((raw_name, value_opt));
        map.entry(lower_name).or_insert(val_for_map);
    }
    (raw_attrs, map)
}

fn find_tag_close(html: &str, from: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(crate) fn parse_html(html: &str) -> ParsedHtml {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut elements: Vec<Element> = Vec::new();
    let mut style_blocks: Vec<String> = Vec::new();
    let mut open_stack: Vec<usize> = Vec::new();

    while i < len {
        let Some(rel_lt) = html[i..].find('<') else {
            break;
        };
        let lt = i + rel_lt;
        if lt + 1 >= len {
            break;
        }
        // HTML comments <!-- ... -->
        if html[lt..].starts_with("<!--") {
            i = html[lt + 4..]
                .find("-->")
                .map(|off| lt + 4 + off + 3)
                .unwrap_or(len);
            continue;
        }
        // Declarations <!DOCTYPE ...> or processing instructions <?...?>
        if matches!(bytes[lt + 1], b'!' | b'?') {
            i = html[lt + 1..]
                .find('>')
                .map(|off| lt + 1 + off + 1)
                .unwrap_or(len);
            continue;
        }
        // Closing tag </tag>
        if bytes[lt + 1] == b'/' {
            let Some(gt) = html[lt + 2..].find('>').map(|off| lt + 2 + off) else {
                break;
            };
            let tag = html[lt + 2..gt].trim().to_ascii_lowercase();
            if !VOID_TAGS.contains(&tag.as_str()) {
                if let Some(pos) = open_stack.iter().rposition(|&idx| elements[idx].tag == tag) {
                    open_stack.truncate(pos);
                }
            }
            i = gt + 1;
            continue;
        }
        // Must start with ASCII tag name letter
        if !bytes[lt + 1].is_ascii_alphabetic() {
            i = lt + 1;
            continue;
        }
        let mut name_end = lt + 1;
        while name_end < len
            && (bytes[name_end].is_ascii_alphanumeric()
                || matches!(bytes[name_end], b'-' | b'_' | b':'))
        {
            name_end += 1;
        }
        let tag_lower = html[lt + 1..name_end].to_ascii_lowercase();
        let Some(gt) = find_tag_close(html, name_end) else {
            break;
        };
        let inner = &html[name_end..gt];
        let trimmed_inner = inner.trim_end();
        let self_closing = trimmed_inner.ends_with('/');
        let attr_slice = if self_closing {
            &trimmed_inner[..trimmed_inner.len().saturating_sub(1)]
        } else {
            inner
        };
        let (raw_attrs, attrs) = parse_start_tag_attrs(attr_slice);
        let parent = open_stack.last().copied();
        let index = elements.len();
        elements.push(Element {
            tag: tag_lower.clone(),
            attrs,
            raw_attrs,
            span_start: lt,
            span_end: gt + 1,
            self_closing,
            index,
            parent,
        });

        i = gt + 1;
        if !self_closing && matches!(tag_lower.as_str(), "style" | "script") {
            let content_end = find_raw_end_tag(html, i, &tag_lower).unwrap_or(len);
            if tag_lower == "style" {
                style_blocks.push(html[i..content_end].to_string());
            }
            i = content_end;
            continue;
        }
        if !self_closing && !VOID_TAGS.contains(&tag_lower.as_str()) {
            open_stack.push(index);
        }
    }

    ParsedHtml {
        elements,
        style_blocks,
    }
}

fn ancestry(elements: &[Element], index: usize) -> Vec<usize> {
    let mut chain = Vec::new();
    let mut current = Some(index);
    while let Some(idx) = current {
        chain.push(idx);
        current = elements[idx].parent;
    }
    chain.reverse();
    chain
}

fn common_ancestor(elements: &[Element], indexes: &[usize]) -> Option<usize> {
    let first = *indexes.first()?;
    let first_chain = ancestry(elements, first);
    let mut common: HashSet<usize> = first_chain.iter().copied().collect();
    for &idx in &indexes[1..] {
        let chain_set: HashSet<usize> = ancestry(elements, idx).into_iter().collect();
        common.retain(|x| chain_set.contains(x));
    }
    first_chain
        .into_iter()
        .rev()
        .find(|cand| common.contains(cand))
}

// ---------------------------------------------------------------------------
// CSS resolution (inline style + <style> rules)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct SimpleSelector {
    pub tag: Option<String>,
    pub element_id: Option<String>,
    pub classes: Vec<String>,
    pub attributes: Vec<(String, Option<String>, Option<String>)>,
    pub specificity: (u8, usize, u8),
}

impl SimpleSelector {
    pub fn matches(&self, element: &Element) -> bool {
        if let Some(ref tag) = self.tag {
            if tag != "*" && tag != &element.tag {
                return false;
            }
        }
        if let Some(ref id) = self.element_id {
            if id != element.element_id() {
                return false;
            }
        }
        if !self.classes.is_empty() {
            let elem_classes = element.classes();
            if self
                .classes
                .iter()
                .any(|c| !elem_classes.contains(&c.as_str()))
            {
                return false;
            }
        }
        for (name, op, val) in &self.attributes {
            let Some(actual) = element.attrs.get(name) else {
                return false;
            };
            let Some(operator) = op.as_deref() else {
                continue;
            };
            let expected = val.as_deref().unwrap_or("");
            match operator {
                "=" if actual != expected => return false,
                "~=" if !actual.split_whitespace().any(|t| t == expected) => return false,
                "^=" if !actual.starts_with(expected) => return false,
                "$=" if !actual.ends_with(expected) => return false,
                "*=" if !actual.contains(expected) => return false,
                _ => {}
            }
        }
        true
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CssRule {
    pub selectors: Vec<SimpleSelector>,
    pub declarations: HashMap<String, String>,
}

fn iter_top_level_rules(css_text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut sel_start = 0usize;
    let mut body_start = 0usize;
    let mut selector = String::new();

    for (pos, ch) in css_text.char_indices() {
        if ch == '{' {
            if depth == 0 {
                selector = css_text[sel_start..pos].trim().to_string();
                body_start = pos + ch.len_utf8();
            }
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                out.push((selector.clone(), css_text[body_start..pos].to_string()));
                sel_start = pos + ch.len_utf8();
            } else if depth < 0 {
                depth = 0;
                sel_start = pos + ch.len_utf8();
            }
        }
    }
    out
}

fn split_top_level(text: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;

    for ch in text.chars() {
        if let Some(q) = quote {
            current.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            current.push(ch);
            continue;
        }
        if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth = depth.saturating_sub(1);
        }
        if ch == separator && depth == 0 {
            parts.push(current);
            current = String::new();
            continue;
        }
        current.push(ch);
    }
    parts.push(current);
    parts
}

pub(crate) fn parse_compound(selector: &str) -> Option<SimpleSelector> {
    static TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let re = TOKEN_RE
        .get_or_init(|| {
            Regex::new(
                r#"^(?:(?P<tag>\*|[A-Za-z][A-Za-z0-9-]*)|#(?P<id>[A-Za-z_][\w-]*)|\.(?P<cls>[A-Za-z_][\w-]*)|\[(?P<attr>[^\]=~^|$*]+)(?:(?P<op>[~^|$*]?=)(?P<value>"[^"]*"|'[^']*'|[^\]]*))?\])"#,
            )
            .ok()
        })
        .as_ref()?;

    let sel = selector.trim();
    if sel.is_empty()
        || sel
            .chars()
            .any(|c| matches!(c, '>' | '+' | '~' | ':' | ',' | ' '))
    {
        return None;
    }

    let mut tag = None;
    let mut element_id = None;
    let mut classes = Vec::new();
    let mut attributes = Vec::new();
    let mut pos = 0usize;

    while pos < sel.len() {
        let caps = re.captures(&sel[pos..])?;
        let whole = caps.get(0)?;
        pos += whole.end();
        if let Some(m) = caps.name("tag") {
            tag = Some(m.as_str().to_ascii_lowercase());
        } else if let Some(m) = caps.name("id") {
            element_id = Some(m.as_str().to_string());
        } else if let Some(m) = caps.name("cls") {
            classes.push(m.as_str().to_string());
        } else if let Some(m) = caps.name("attr") {
            let name = m.as_str().trim().to_ascii_lowercase();
            let op = caps.name("op").map(|o| o.as_str().to_string());
            let val = caps.name("value").map(|v| {
                v.as_str()
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string()
            });
            attributes.push((name, op, val));
        }
    }

    let specificity = (
        u8::from(element_id.is_some()),
        classes.len() + attributes.len(),
        u8::from(tag.is_some()),
    );
    Some(SimpleSelector {
        tag,
        element_id,
        classes,
        attributes,
        specificity,
    })
}

fn parse_declarations(body: &str) -> HashMap<String, String> {
    let mut decls = HashMap::new();
    for chunk in body.split(';') {
        let Some((name, val)) = chunk.split_once(':') else {
            continue;
        };
        decls.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
    }
    decls
}

fn build_rule(selector_text: &str, body: &str) -> Option<CssRule> {
    let declarations = parse_declarations(body);
    if declarations.is_empty() {
        return None;
    }
    let selectors: Vec<SimpleSelector> = split_top_level(selector_text, ',')
        .into_iter()
        .filter_map(|part| parse_compound(&part))
        .collect();
    if selectors.is_empty() {
        return None;
    }
    Some(CssRule {
        selectors,
        declarations,
    })
}

pub(crate) fn parse_css(css_text: &str) -> Vec<CssRule> {
    static COMMENT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let cleaned = match COMMENT_RE.get_or_init(|| Regex::new(r"(?s)/\*.*?\*/").ok()) {
        Some(re) => re.replace_all(css_text, "").into_owned(),
        None => css_text.to_string(),
    };

    let mut rules = Vec::new();
    for (selector_text, body) in iter_top_level_rules(&cleaned) {
        if selector_text.starts_with('@') {
            for (nested_sel, nested_body) in iter_top_level_rules(&body) {
                if let Some(rule) = build_rule(&nested_sel, &nested_body) {
                    rules.push(rule);
                }
            }
            continue;
        }
        if let Some(rule) = build_rule(&selector_text, &body) {
            rules.push(rule);
        }
    }
    rules
}

pub(crate) fn inline_declarations(element: &Element) -> HashMap<String, String> {
    match element.attrs.get("style") {
        Some(style) if !style.is_empty() => parse_declarations(style),
        _ => HashMap::new(),
    }
}

fn is_integer(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    let rest = s.strip_prefix(['+', '-']).unwrap_or(s);
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn is_number(raw: &str) -> bool {
    static NUM_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(re) = NUM_RE.get_or_init(|| Regex::new(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$").ok()) else {
        return false;
    };
    re.is_match(raw.trim())
}

fn to_f64(raw: Option<&str>) -> Option<f64> {
    let text = raw?.trim();
    if !is_number(text) {
        return None;
    }
    text.parse::<f64>().ok()
}

/// Resolve the CSS `z-index` of an element from inline style or `<style>` rules.
pub(crate) fn resolve_z_index(
    element: &Element,
    rules: &[CssRule],
) -> (Option<i64>, Option<String>) {
    let inline = inline_declarations(element);
    if let Some(raw_ref) = inline.get("z-index") {
        let raw = raw_ref.trim().to_string();
        if is_integer(&raw) {
            return (raw.parse::<i64>().ok(), Some(raw));
        }
        return (None, Some(raw));
    }

    let mut best_rule: Option<&CssRule> = None;
    let mut best_spec: (u8, usize, u8) = (0, 0, 0);
    let mut found = false;
    for rule in rules {
        if !rule.declarations.contains_key("z-index") {
            continue;
        }
        for sel in &rule.selectors {
            if !sel.matches(element) {
                continue;
            }
            if !found || sel.specificity > best_spec {
                best_spec = sel.specificity;
                best_rule = Some(rule);
                found = true;
            }
            break;
        }
    }
    let Some(rule) = best_rule else {
        return (None, None);
    };
    let raw = rule
        .declarations
        .get("z-index")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if is_integer(&raw) {
        (raw.parse::<i64>().ok(), Some(raw))
    } else {
        (None, Some(raw))
    }
}

// ---------------------------------------------------------------------------
// Layer helpers
// ---------------------------------------------------------------------------

pub(crate) fn layer_identity(element: &Element) -> String {
    if let Some(declared) = element.attrs.get(LAYER_ATTRIBUTE) {
        let trimmed = declared.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    for cls in element.classes() {
        let lowered = cls.to_ascii_lowercase();
        if let Some(rest) = lowered.strip_prefix(LAYER_CLASS_PREFIX) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn is_timed(element: &Element) -> bool {
    element.attrs.contains_key("data-start") || element.attrs.contains_key("data-duration")
}

pub(crate) fn is_composition_container(element: &Element) -> bool {
    element.attrs.contains_key("data-composition-id")
        || element.attrs.contains_key("data-composition-src")
}

pub(crate) fn is_layer(element: &Element) -> bool {
    is_timed(element) && !is_composition_container(element)
}

pub(crate) fn find_composition_root(elements: &[Element]) -> Option<&Element> {
    let declared: Vec<&Element> = elements
        .iter()
        .filter(|e| e.attrs.contains_key("data-composition-id"))
        .collect();
    if !declared.is_empty() {
        if let Some(outer) = declared
            .iter()
            .copied()
            .find(|e| !e.attrs.contains_key("data-composition-src"))
        {
            return Some(outer);
        }
        return declared.first().copied();
    }
    let timed: Vec<usize> = elements
        .iter()
        .filter(|e| is_timed(e))
        .map(|e| e.index)
        .collect();
    let common = common_ancestor(elements, &timed)?;
    elements.get(common)
}

// ---------------------------------------------------------------------------
// Validation rules
// ---------------------------------------------------------------------------

fn check_root_composition(elements: &[Element]) -> Vec<String> {
    let mut violations = Vec::new();
    let Some(root) = find_composition_root(elements) else {
        violations.push(
            "No element carries 'data-composition-id' - add data-composition-id=\"<id>\" to the root \
             composition element that holds the layers (the HyperFrames runtime requires it)."
                .to_string(),
        );
        return violations;
    };

    let label = root.describe();
    match root.attrs.get("data-composition-id") {
        None => violations.push(format!(
            "Root composition element {label} is missing 'data-composition-id' - add \
             data-composition-id=\"<id>\" to it (the HyperFrames runtime requires it)."
        )),
        Some(val) if val.trim().is_empty() => violations.push(format!(
            "Root composition element {label} has an empty 'data-composition-id' - set a non-empty composition id."
        )),
        _ => {}
    }

    for (dim, example) in [("data-width", "1920"), ("data-height", "1080")] {
        match root.attrs.get(dim) {
            None => violations.push(format!(
                "Root composition element {label} is missing '{dim}' - set {dim}=\"{example}\" \
                 so the renderer knows the canvas size."
            )),
            Some(raw) if raw.trim().is_empty() => violations.push(format!(
                "Root composition element {label} has an empty '{dim}' - set {dim}=\"{example}\" \
                 so the renderer knows the canvas size."
            )),
            Some(raw) if !is_number(raw) => violations.push(format!(
                "Root composition element {label} has a non-numeric '{dim}' (\"{raw}\") - use a \
                 pixel number, e.g. {dim}=\"{example}\"."
            )),
            _ => {}
        }
    }
    violations
}

fn check_layers(elements: &[Element], rules: &[CssRule]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut identities: HashSet<String> = HashSet::new();

    for element in elements {
        if !is_layer(element) {
            continue;
        }
        let label = element.describe();
        let identity = layer_identity(element);
        if !identity.is_empty() {
            identities.insert(identity);
        }

        match element.attrs.get("data-start") {
            None => violations.push(format!(
                "Layer {label} is missing 'data-start' - add data-start=\"0\" (seconds) so the runtime \
                 knows when the layer appears."
            )),
            Some(raw) if raw.trim().is_empty() => violations.push(format!(
                "Layer {label} has an empty 'data-start' - add data-start=\"0\" (seconds)."
            )),
            Some(raw) if !is_number(raw) => violations.push(format!(
                "Layer {label} has a non-numeric 'data-start' (\"{raw}\") - use seconds, e.g. data-start=\"0\"."
            )),
            _ => {}
        }

        match element.attrs.get("data-duration") {
            None => violations.push(format!(
                "Layer {label} is missing 'data-duration' - add data-duration=\"4.2\" (seconds) so the \
                 runtime knows how long the layer stays on screen."
            )),
            Some(raw) if raw.trim().is_empty() => violations.push(format!(
                "Layer {label} has an empty 'data-duration' - add data-duration=\"4.2\" (seconds)."
            )),
            Some(raw) if !is_number(raw) => violations.push(format!(
                "Layer {label} has a non-numeric 'data-duration' (\"{raw}\") - use seconds, \
                 e.g. data-duration=\"4.2\"."
            )),
            Some(raw) => {
                if let Ok(v) = raw.trim().parse::<f64>() {
                    if v <= 0.0 {
                        violations.push(format!(
                            "Layer {label} has a non-positive 'data-duration' (\"{raw}\") - set a duration \
                             greater than 0 seconds."
                        ));
                    }
                }
            }
        }

        let (z_index, raw_z_index) = resolve_z_index(element, rules);
        let track_index = element.attrs.get("data-track-index");
        if z_index.is_none() {
            if let Some(raw_z) = raw_z_index {
                violations.push(format!(
                    "Layer {label} has a non-numeric CSS 'z-index' (\"{raw_z}\") - use an explicit \
                     integer z-index (e.g. z-index: 10); 'auto' does not define a deterministic paint order."
                ));
            } else if track_index.is_some() {
                violations.push(format!(
                    "Layer {label} uses 'data-track-index' but has no CSS 'z-index' - HyperFrames never reads \
                     data-track-index for paint order (it is display-only); set an explicit CSS z-index instead."
                ));
            } else {
                violations.push(format!(
                    "Layer {label} has no CSS 'z-index' - add z-index to its style (or a CSS rule) so the \
                     paint order is deterministic."
                ));
            }
        }
    }

    for required in REQUIRED_LAYERS {
        if !identities.contains(required) {
            violations.push(format!(
                "Template has no '{required}' layer - add at least one timed element declaring \
                 {LAYER_ATTRIBUTE}=\"{required}\" (or class=\"{LAYER_CLASS_PREFIX}{required}\") with \
                 data-start, data-duration and a CSS z-index."
            ));
        }
    }
    violations
}

fn check_variable_declarations(label: &str, raw: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) else {
        return vec![format!(
            "Element {label} has a malformed 'data-composition-variables' - it must be valid JSON, an \
             array of declarations like [{{\"id\":\"ink\",\"type\":\"color\",\"label\":\"Ink\",\"default\":\"#0b0b0d\"}}]."
        )];
    };
    let Some(arr) = parsed.as_array() else {
        return vec![format!(
            "Element {label} has a malformed 'data-composition-variables' - it must be a JSON array of \
             variable declarations, e.g. [{{\"id\":\"ink\",\"type\":\"color\"}}]."
        )];
    };
    let mut violations = Vec::new();
    for (pos, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            violations.push(format!(
                "Element {label} has a malformed 'data-composition-variables' entry #{pos} - every \
                 entry must be an object with id, type, label and default."
            ));
            continue;
        };
        let has_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_id {
            violations.push(format!(
                "Element {label} has a 'data-composition-variables' entry #{pos} without an 'id' - \
                 give every variable a unique id."
            ));
        }
        let has_type = obj
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_type {
            violations.push(format!(
                "Element {label} has a 'data-composition-variables' entry #{pos} without a 'type' - \
                 declare the variable type (e.g. \"color\", \"string\", \"number\")."
            ));
        }
    }
    violations
}

fn check_variable_values(label: &str, raw: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Object(_)) => Vec::new(),
        Ok(_) => vec![format!(
            "Element {label} has a malformed 'data-variable-values' - it must be a JSON object keyed by \
             variable id, e.g. {{\"ink\":\"#101010\"}}."
        )],
        Err(_) => vec![format!(
            "Element {label} has a malformed 'data-variable-values' - it must be valid JSON, an object \
             keyed by variable id, e.g. {{\"ink\":\"#101010\"}}."
        )],
    }
}

fn check_optional_capabilities(elements: &[Element]) -> Vec<String> {
    let mut violations = Vec::new();
    for element in elements {
        let label = element.describe();
        if let Some(raw_vars) = element.attrs.get("data-composition-variables") {
            violations.extend(check_variable_declarations(&label, raw_vars));
        }
        if let Some(raw_vals) = element.attrs.get("data-variable-values") {
            violations.extend(check_variable_values(&label, raw_vals));
        }
        if let Some(raw_vol) = element.attrs.get("data-volume") {
            if !is_number(raw_vol) {
                violations.push(format!(
                    "Element {label} has a non-numeric 'data-volume' (\"{raw_vol}\") - use a gain number \
                     (1 = 0 dB, 0 = silence)."
                ));
            }
        }
        if let Some(raw_media_start) = element.attrs.get("data-media-start") {
            if !is_number(raw_media_start) {
                violations.push(format!(
                    "Element {label} has a non-numeric 'data-media-start' (\"{raw_media_start}\") - use \
                     seconds, e.g. data-media-start=\"0\"."
                ));
            }
        }
    }
    violations
}

/// Validate a Mode B HTML template and return every contract violation (empty vec == valid).
pub fn validate_template(html: &str) -> Vec<String> {
    let parsed = parse_html(html);
    let rules = parse_css(&parsed.style_blocks.join("\n"));
    let mut violations = Vec::new();
    violations.extend(check_root_composition(&parsed.elements));
    violations.extend(check_layers(&parsed.elements, &rules));
    violations.extend(check_optional_capabilities(&parsed.elements));
    violations
}

/// Validate a Mode B HTML template and return `MediaError::TemplateContract` on any violation.
pub fn assert_valid_template(html: &str) -> Result<(), MediaError> {
    let violations = validate_template(html);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(MediaError::TemplateContract(violations))
    }
}

/// Return metadata for every timed layer in the template.
pub fn extract_layers(html: &str) -> Vec<LayerInfo> {
    let parsed = parse_html(html);
    let rules = parse_css(&parsed.style_blocks.join("\n"));
    parsed
        .elements
        .iter()
        .filter(|e| is_layer(e))
        .map(|element| {
            let (z_index, _) = resolve_z_index(element, &rules);
            let name = if !element.element_id().is_empty() {
                element.element_id().to_string()
            } else {
                format!("{}[{}]", element.tag, element.index)
            };
            LayerInfo {
                name,
                layer: layer_identity(element),
                start: to_f64(element.attrs.get("data-start").map(|s| s.as_str())),
                duration: to_f64(element.attrs.get("data-duration").map(|s| s.as_str())),
                z_index,
                has_clip_class: element.classes().contains(&CLIP_CLASS),
                track_index: element.attrs.get("data-track-index").cloned(),
            }
        })
        .collect()
}
