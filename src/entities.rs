//! Entity browser for `ha <type> …` (lights, switches, climate, automations, devices, …):
//! list / toggle entities, light & automation menus, device search — plus a generic
//! service call. Script Filter JSON for `list`, a notification line for `control`.

use crate::{agent, cfg, http_err, Cfg};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SERVICES: &[&str] = &[
    "light", "switch", "fan", "cover", "lock", "climate", "automation", "script", "input_boolean", "input_number",
    "input_select", "input_text", "input_datetime", "input_button", "button", "counter", "timer",
];

const AUTOMATION_ACTIONS: &[&str] = &["edit", "traces", "turn_on", "turn_off", "trigger", "trigger_check"];

// ---------------------------------------------------------------- HTTP

fn get(c: &Cfg, path: &str) -> Result<Value, String> {
    agent(10)
        .get(&format!("{}{path}", c.url))
        .set("Authorization", &format!("Bearer {}", c.token))
        .call()
        .map_err(http_err)?
        .into_json()
        .map_err(|e| e.to_string())
}

fn post(c: &Cfg, path: &str, body: Value) -> Result<String, String> {
    agent(15)
        .post(&format!("{}{path}", c.url))
        .set("Authorization", &format!("Bearer {}", c.token))
        .send_json(body)
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => code.to_string(),
            ureq::Error::Transport(t) => t.to_string(),
        })?
        .into_string()
        .map_err(|e| e.to_string())
}

fn states(c: &Cfg) -> Vec<Value> {
    get(c, "/api/states").ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn state_of(c: &Cfg, id: &str) -> Value {
    get(c, &format!("/api/states/{id}")).unwrap_or_else(|_| json!({ "entity_id": id }))
}

pub fn post_json(c: &Cfg, path: &str, body: Value) -> Result<String, String> {
    post(c, path, body)
}

/// Generic service call: `hass call script.my_script '{"key":"value"}'`.
pub fn call(service: &str, data: &str) -> Result<(), String> {
    let c = cfg()?;
    let (d, sv) = service.split_once('.').ok_or("service must be domain.service")?;
    let body: Value = if data.trim().is_empty() { json!({}) } else { serde_json::from_str(data).map_err(|e| e.to_string())? };
    post(&c, &format!("/api/services/{d}/{sv}"), body).map(|_| ())
}

// ---------------------------------------------------------------- helpers

fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    let mut cur = v;
    for p in path {
        cur = &cur[*p];
    }
    cur.as_str().unwrap_or("")
}

fn name(e: &Value) -> String {
    match &e["attributes"]["friendly_name"] {
        Value::String(n) => n.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn state_str(e: &Value) -> String {
    match &e["state"] {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn domain(id: &str) -> &str {
    id.split('.').next().unwrap_or("")
}

/// URI.encode_www_form: unreserved kept, space -> '+', rest percent-encoded.
fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn base(c: &Cfg) -> String {
    c.url.trim_end_matches('/').to_string()
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut pos = 0;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            if !text.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if i == parts.len() - 1 {
            return text.len() >= pos + part.len() && text.ends_with(part);
        } else {
            match text[pos..].find(part) {
                Some(j) => pos += j + part.len(),
                None => return false,
            }
        }
    }
    pos == text.len()
}

fn excluded() -> Vec<String> {
    crate::var("EXCLUDED_ENTITIES")
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_default()
}

/// Ruby String#to_i: leading integer, 0 if none.
fn ruby_to_i(s: &str) -> i64 {
    let t = s.trim_start();
    let mut end = 0;
    for (i, ch) in t.char_indices() {
        if ch.is_ascii_digit() || (i == 0 && (ch == '-' || ch == '+')) {
            end = i + ch.len_utf8();
        } else {
            break;
        }
    }
    t[..end].parse().unwrap_or(0)
}

/// Ruby String#split(sep): trailing empty fields dropped.
fn ruby_split(s: &str, sep: &str) -> Vec<String> {
    let mut v: Vec<String> = s.split(sep).map(str::to_string).collect();
    while v.last().map(|x| x.is_empty()).unwrap_or(false) {
        v.pop();
    }
    v
}

/// Domain for a keyword, accepting plurals: "lights" -> "light", "switches" -> "switch".
pub fn domain_for(word: &str) -> Option<&'static str> {
    // short aliases so you don't have to type the whole word
    match word {
        "auto" | "autos" => return Some("automation"),
        "sw" => return Some("switch"),
        _ => {}
    }
    SERVICES
        .iter()
        .copied()
        .find(|d| word == *d || word == format!("{d}s") || word == format!("{d}es"))
}

fn is_devices_word(w: &str) -> bool {
    w == "device" || w == "devices" || w == "dev"
}

fn is_todo_word(w: &str) -> bool {
    w == "todo" || w == "todos"
}

/// True when `ha <query>` should browse entities instead of asking Assist.
pub fn is_browse_query(q: &str) -> bool {
    let w = q.trim_start().split(' ').next().unwrap_or("").to_lowercase();
    is_devices_word(&w) || is_todo_word(&w) || domain_for(&w).is_some()
}

pub fn icon_path(entity_type: &str, state: &str) -> String {
    let state_file = format!("{entity_type}-{state}.png");
    let generic = format!("{entity_type}.png");
    if Path::new("icons").join(&state_file).exists() {
        format!("icons/{state_file}")
    } else if Path::new("icons").join(&generic).exists() {
        format!("icons/{generic}")
    } else {
        "icon.png".into()
    }
}

fn icon(entity_type: &str, state: &str) -> Value {
    json!({ "path": icon_path(entity_type, state) })
}

fn config_id(e: &Value) -> Option<String> {
    e["attributes"]["id"].as_str().filter(|x| !x.is_empty()).map(str::to_string)
}

/// Browser URL for an entity: automation/script editor when it has one, else more-info.
fn entity_url(c: &Cfg, e: &Value) -> (String, String) {
    let id = s(e, &["entity_id"]);
    if id.starts_with("todo.") {
        return (format!("{}/todo?entity_id={}", base(c), form_encode(id)), format!("Open {id} in browser"));
    }
    if let Some(object_id) = id.strip_prefix("script.") {
        return (format!("{}/config/script/edit/{}", base(c), form_encode(object_id)), format!("Edit {id} in browser"));
    }
    if id.starts_with("automation.") {
        if let Some(cid) = config_id(e) {
            return (format!("{}/config/automation/edit/{}", base(c), form_encode(&cid)), format!("Edit {id} in browser"));
        }
    }
    (format!("{}/?more-info-entity-id={}", base(c), form_encode(id)), format!("Open {id} in browser"))
}

/// Option+Enter opens in browser; Shift / Cmd+Y quick-looks it.
fn with_browser_mod(mut item: Value, c: &Cfg, e: &Value) -> Value {
    let (url, label) = entity_url(c, e);
    item["quicklookurl"] = json!(url);
    if !item["mods"].is_object() {
        item["mods"] = json!({});
    }
    item["mods"]["alt"] = json!({ "valid": true, "arg": url, "subtitle": label });
    item
}

fn brightness_pct(e: &Value) -> Option<i64> {
    e["attributes"]["brightness"].as_f64().map(|b| (b / 255.0 * 100.0) as i64)
}

// ---------------------------------------------------------------- time ("last triggered 3h ago")

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse ISO 8601 "YYYY-MM-DDTHH:MM:SS[.f][Z|±HH:MM]" to unix seconds.
fn parse_iso(ts: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let mut secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se;
    let rest = &ts[19..];
    let tz = rest.trim_start_matches(|ch: char| ch == '.' || ch.is_ascii_digit());
    if let Some(sign) = tz.chars().next().filter(|ch| *ch == '+' || *ch == '-') {
        let oh: i64 = tz.get(1..3)?.parse().ok()?;
        let om: i64 = tz.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
        let off = oh * 3600 + om * 60;
        secs -= if sign == '+' { off } else { -off };
    }
    Some(secs)
}

pub fn last_triggered(e: &Value) -> String {
    match e["attributes"]["last_triggered"].as_str() {
        Some(ts) => match parse_iso(ts) {
            Some(t) => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                let sec = now - t;
                let ago = if sec < 60 {
                    "just now".to_string()
                } else if sec < 3600 {
                    format!("{}m ago", sec / 60)
                } else if sec < 86_400 {
                    format!("{}h ago", sec / 3600)
                } else {
                    format!("{}d ago", sec / 86_400)
                };
                format!("Last triggered {ago}")
            }
            None => format!("Last triggered {ts}"),
        },
        None => "Never triggered".into(),
    }
}

// ---------------------------------------------------------------- list

pub fn list(query: Option<&str>) -> Value {
    let c = match cfg() {
        Ok(c) => c,
        Err(e) => return json!({ "items": [{ "title": e, "subtitle": "Run ha:url / ha:token", "valid": false, "icon": { "path": "icon.png" } }] }),
    };
    let filter = query.map(str::to_string);
    let trimmed = filter.as_deref().unwrap_or("").trim_start().to_string();
    let mut words = trimmed.splitn(2, ' ');
    if let Some(w) = words.next() {
        if is_devices_word(w) {
            return devices_list(&c, words.next().unwrap_or(""));
        }
        if is_todo_word(w) {
            return todo_list(&c, words.next().unwrap_or(""));
        }
    }

    let options = filter.as_deref().map(|f| ruby_split(f, "%")).unwrap_or_default();
    let (dom, name_filter) = split_domain(options.first().map(String::as_str));
    let brightness = if options.len() == 2 && ruby_to_i(&options[1]) > 0 { Some(options[1].clone()) } else { None };
    let services: Vec<&str> = match dom {
        Some(d) => vec![d],
        None => SERVICES.to_vec(),
    };
    let excl = excluded();
    let candidates: Vec<Value> = states(&c)
        .into_iter()
        .filter(|e| {
            let id = s(e, &["entity_id"]);
            let skip = excl.iter().any(|p| if p.contains('*') { wildcard_match(p, id) } else { p == id });
            !skip && services.iter().any(|sv| id.starts_with(&format!("{sv}.")))
        })
        .collect();

    // `ha lights <exact name> [...]` / `ha automations <exact name> [...]` open that entity's menu.
    if let (Some(d), Some(nf)) = (dom, name_filter.as_deref()) {
        let menu = match d {
            "light" => match_by_name(&candidates, nf, |t| light_parse(t).is_some()).map(|(e, t)| light_items(&e, &t)),
            "automation" => match_by_name(&candidates, nf, automation_valid_tail).map(|(e, t)| automation_items(&e, &t)),
            _ => None,
        };
        if let Some((entity, items)) = menu {
            let items: Vec<Value> = items.into_iter().map(|i| with_browser_mod(i, &c, &entity)).collect();
            return json!({ "items": items });
        }
    }

    let nf = name_filter.as_deref().map(str::to_lowercase);
    let shown: Vec<Value> = candidates
        .into_iter()
        .filter(|e| match &nf {
            None => true,
            Some(f) => e["attributes"]["friendly_name"].as_str().map(|n| n.to_lowercase().contains(f)).unwrap_or(false),
        })
        .collect();
    json!({ "items": entity_items(&shown, &c, brightness.as_deref(), dom) })
}

/// "light living" -> (Some("light"), Some("living")); first word is a domain only if supported.
fn split_domain(filter: Option<&str>) -> (Option<&'static str>, Option<String>) {
    let Some(f) = filter else { return (None, None) };
    let t = f.trim_start();
    let mut parts = t.splitn(2, ' ');
    let word = parts.next().unwrap_or("");
    match domain_for(word) {
        None => (None, Some(f.to_string())),
        Some(d) => {
            let rest = parts.next().unwrap_or("").trim().to_string();
            (Some(d), if rest.is_empty() { None } else { Some(rest) })
        }
    }
}

/// Entity whose friendly name prefixes `query` (longest name wins); (entity, tail).
fn match_by_name(entities: &[Value], query: &str, valid_tail: impl Fn(&str) -> bool) -> Option<(Value, String)> {
    let q = query.to_lowercase();
    let best = entities
        .iter()
        .filter_map(|e| {
            let n = name(e).to_lowercase();
            if n.is_empty() {
                None
            } else if q == n {
                Some((e, String::new(), n))
            } else if q.starts_with(&format!("{n} ")) {
                Some((e, q[n.len()..].trim().to_string(), n))
            } else {
                None
            }
        })
        .max_by_key(|(e, _, n)| (n.chars().count(), state_str(e) != "unavailable"))?;
    valid_tail(&best.1).then(|| (best.0.clone(), best.1))
}

pub fn entity_items(entities: &[Value], c: &Cfg, brightness: Option<&str>, list_domain: Option<&str>) -> Vec<Value> {
    entities
        .iter()
        .map(|e| {
            let mut item = entity_item(e, c, brightness, list_domain);
            let id = s(e, &["entity_id"]);
            if !SERVICES.contains(&domain(id)) {
                item["arg"] = json!(format!("{id} open"));
                let sub = format!("{} · Enter: open in browser", item["subtitle"].as_str().unwrap_or(""));
                item["subtitle"] = json!(sub);
            }
            item
        })
        .collect()
}

fn entity_item(e: &Value, c: &Cfg, brightness: Option<&str>, list_domain: Option<&str>) -> Value {
    let id = s(e, &["entity_id"]);
    let t = domain(id);
    let state = state_str(e);
    let mut subtitle = format!("State: {}", state.replace('_', " "));
    if t == "light" && state == "on" {
        subtitle.push_str(&format!(", brightness: {}%", brightness_pct(e).unwrap_or(0)));
    } else if t == "automation" || t == "script" {
        subtitle.push_str(&format!(" · {}", last_triggered(e)));
    } else if t == "climate" {
        let a = &e["attributes"];
        if let Some(cur) = a["current_temperature"].as_f64() {
            subtitle.push_str(&format!(", now {cur}°"));
        }
        if let Some(target) = a["temperature"].as_f64() {
            subtitle.push_str(&format!(", target {target}°"));
        }
    }
    let n = e["attributes"]["friendly_name"].clone();
    let arg = format!("{id} {}", brightness.unwrap_or(""));
    let item = json!({ "uid": id, "title": n, "subtitle": subtitle, "arg": arg, "icon": icon(t, &state) });
    let mut item = with_browser_mod(item, c, e);
    if t != "light" && t != "automation" {
        return item;
    }
    let menu_keyword = format!("{} {} ", if t == "automation" { "auto" } else { "lights" }, name(e));
    if list_domain == Some(t) {
        // In `ha lights` / `ha automations`, Enter opens the menu; Cmd+Enter toggles.
        item["valid"] = json!(false);
        item["autocomplete"] = json!(menu_keyword);
        item["mods"]["cmd"] = json!({ "valid": true, "arg": arg, "subtitle": format!("Toggle {}", name(e)) });
    } else {
        item["autocomplete"] = json!(menu_keyword);
    }
    item
}

// ---------------------------------------------------------------- light menu

const LIGHT_KEYWORDS: &[&str] = &["toggle", "brightness", "color"];
const BRIGHTNESS_PRESETS: &[i64] = &[100, 75, 50, 25, 10];
const WHITES: &[(&str, &str)] = &[("Warm white", "warm_white"), ("Neutral white", "neutral_white"), ("Cool white", "cool_white")];
const COLORS: &[&str] = &["red", "orange", "yellow", "green", "cyan", "blue", "purple", "magenta", "pink"];
const COLOR_MODES: &[&str] = &["hs", "xy", "rgb", "rgbw", "rgbww"];

fn white_kelvin(slug: &str) -> Option<i64> {
    match slug {
        "warm_white" => Some(2700),
        "neutral_white" => Some(4000),
        "cool_white" => Some(6500),
        _ => None,
    }
}

enum LightTail {
    Menu(String),
    Brightness(String),
    Color(String),
}

fn light_parse(tail: &str) -> Option<LightTail> {
    let w: Vec<&str> = tail.split_whitespace().collect();
    match w.as_slice() {
        [] => Some(LightTail::Menu(String::new())),
        ["brightness", rest @ ..] => Some(LightTail::Brightness(rest.join(" "))),
        ["color", rest @ ..] => Some(LightTail::Color(rest.join(" "))),
        [word] => {
            if word.parse::<i64>().is_ok() {
                Some(LightTail::Brightness(word.to_string()))
            } else if LIGHT_KEYWORDS.iter().any(|k| k.starts_with(word)) {
                Some(LightTail::Menu(word.to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn color_modes(l: &Value) -> Option<Vec<String>> {
    l["attributes"]["supported_color_modes"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
}
fn supports_brightness(l: &Value) -> bool {
    color_modes(l).map(|m| m != ["onoff"]).unwrap_or(true)
}
fn supports_rgb(l: &Value) -> bool {
    color_modes(l).map(|m| m.iter().any(|x| COLOR_MODES.contains(&x.as_str()))).unwrap_or(true)
}
fn supports_color_temp(l: &Value) -> bool {
    color_modes(l).map(|m| m.iter().any(|x| x == "color_temp")).unwrap_or(true)
}

fn brightness_suffix(l: &Value, prefix: &str) -> String {
    match (state_str(l).as_str(), l["attributes"]["brightness"].as_f64()) {
        ("on", Some(b)) => format!(" ({prefix}{}%)", (b / 255.0 * 100.0) as i64),
        _ => String::new(),
    }
}

fn light_items(l: &Value, tail: &str) -> (Value, Vec<Value>) {
    let id = s(l, &["entity_id"]).to_string();
    let n = name(l);
    let ac = |suffix: &str| format!("lights {n} {suffix}");
    let items: Vec<Value> = match light_parse(tail) {
        None => Vec::new(),
        Some(LightTail::Menu(filter)) => {
            let state = state_str(l);
            let mut v: Vec<(&str, Value)> = vec![(
                "toggle",
                json!({ "title": "Toggle", "subtitle": format!("{n} is {state}{}", brightness_suffix(l, "")), "arg": id, "icon": icon("light", &state) }),
            )];
            if supports_brightness(l) {
                v.push(("brightness", json!({ "title": "Set brightness", "subtitle": format!("Pick a level, or type a number (e.g. {n} 40)"),
                    "valid": false, "autocomplete": ac("brightness "), "icon": icon("light", "on") })));
            }
            if supports_rgb(l) || supports_color_temp(l) {
                v.push(("color", json!({ "title": "Set color", "subtitle": "Pick a color, or type a CSS color name",
                    "valid": false, "autocomplete": ac("color "), "icon": icon("light", "on") })));
            }
            v.into_iter()
                .filter(|(k, _)| k.starts_with(filter.as_str()))
                .map(|(k, mut i)| {
                    i["uid"] = json!(format!("{id}.{k}"));
                    i
                })
                .collect()
        }
        Some(LightTail::Brightness(value)) => {
            let levels: Vec<i64> = match value.parse::<i64>() {
                Ok(x) if (0..=100).contains(&x) => vec![x],
                _ => BRIGHTNESS_PRESETS.to_vec(),
            };
            levels
                .into_iter()
                .map(|x| {
                    json!({ "title": format!("Set brightness to {x}%"), "subtitle": format!("{n}{}", brightness_suffix(l, "currently ")),
                        "arg": format!("{id} brightness {x}"), "autocomplete": ac(&format!("brightness {x}")),
                        "icon": icon("light", if x == 0 { "off" } else { "on" }) })
                })
                .collect()
        }
        Some(LightTail::Color(value)) => {
            let filter = value.to_lowercase().replace(' ', "_");
            let mut palette: Vec<(String, String)> = Vec::new();
            if supports_color_temp(l) {
                palette.extend(WHITES.iter().map(|(t, sl)| (t.to_string(), sl.to_string())));
            }
            if supports_rgb(l) {
                palette.extend(COLORS.iter().map(|c| (format!("{}{}", c[..1].to_uppercase(), &c[1..]), c.to_string())));
            }
            let mut matches: Vec<(String, String)> = palette.into_iter().filter(|(_, sl)| sl.contains(&filter)).collect();
            if !filter.is_empty() && supports_rgb(l) && matches.is_empty() {
                matches.push((format!("Set color to {value}"), filter.replace('_', "")));
            }
            matches
                .into_iter()
                .map(|(t, sl)| {
                    json!({ "title": t, "subtitle": n, "arg": format!("{id} color {sl}"),
                        "autocomplete": ac(&format!("color {sl}")), "icon": icon("light", "on") })
                })
                .collect()
        }
    };
    (l.clone(), items)
}

// ---------------------------------------------------------------- automation menu

const AUTOMATION_KEYS: &[&str] = &["edit", "traces", "enable", "disable", "toggle", "run", "check", "conditions"];

fn automation_valid_tail(tail: &str) -> bool {
    let w: Vec<&str> = tail.split_whitespace().collect();
    match w.as_slice() {
        [] => true,
        [word] => AUTOMATION_KEYS.iter().any(|k| k.starts_with(word)),
        _ => false,
    }
}

fn automation_items(a: &Value, filter: &str) -> (Value, Vec<Value>) {
    let filter = filter.trim();
    let id = s(a, &["entity_id"]).to_string();
    let state = state_str(a);
    let on = state == "on";
    let editable = config_id(a).is_some();
    let n = name(a);
    let mut v: Vec<(Vec<&str>, Value)> = vec![(
        vec!["edit"],
        json!({ "title": if editable { "Edit in browser" } else { "Open in browser" },
                "subtitle": if editable { "Open the automation editor" } else { "No config id (YAML-only): opens the entity dialog" },
                "arg": format!("{id} edit"), "icon": icon("automation", &state) }),
    )];
    if editable {
        v.push((vec!["traces"], json!({ "title": "Show traces in browser", "subtitle": last_triggered(a),
            "arg": format!("{id} traces"), "icon": icon("automation", &state) })));
    }
    if on {
        v.push((vec!["disable", "toggle"], json!({ "title": "Disable", "subtitle": format!("{n} is on: turn it off"),
            "arg": format!("{id} turn_off"), "icon": icon("automation", "off") })));
    } else {
        v.push((vec!["enable", "toggle"], json!({ "title": "Enable", "subtitle": format!("{n} is {state}: turn it on"),
            "arg": format!("{id} turn_on"), "icon": icon("automation", "on") })));
    }
    v.push((vec!["run"], json!({ "title": "Run now", "subtitle": "Run the actions, skipping conditions",
        "arg": format!("{id} trigger"), "icon": icon("automation", &state) })));
    v.push((vec!["check", "conditions"], json!({ "title": "Run if conditions pass", "subtitle": "Run the actions only when the conditions are met",
        "arg": format!("{id} trigger_check"), "icon": icon("automation", &state) })));
    let items = v
        .into_iter()
        .filter(|(keys, _)| keys.iter().any(|k| k.starts_with(filter)))
        .map(|(keys, mut i)| {
            i["uid"] = json!(format!("{id}.{}", keys[0]));
            i["autocomplete"] = json!(format!("auto {n} {}", keys[0]));
            i
        })
        .collect();
    (a.clone(), items)
}

// ---------------------------------------------------------------- devices

const DEVICE_TEMPLATE: &str = r#"{%- set ns = namespace(ids=[], devs=[]) -%}
{%- for s in states -%}
  {%- set d = device_id(s.entity_id) -%}
  {%- if d and d not in ns.ids -%}{%- set ns.ids = ns.ids + [d] -%}{%- endif -%}
{%- endfor -%}
{%- for d in ns.ids -%}
  {%- set ns.devs = ns.devs + [{
    "id": d,
    "name": device_attr(d, 'name_by_user') or device_attr(d, 'name'),
    "area": area_name(d),
    "manufacturer": device_attr(d, 'manufacturer'),
    "model": device_attr(d, 'model'),
    "entities": device_entities(d)
  }] -%}
{%- endfor -%}
{{ ns.devs | to_json }}
"#;
const SEP: &str = "›";

fn device_url(c: &Cfg, id: &str) -> String {
    format!("{}/config/devices/device/{}", base(c), form_encode(id))
}

fn dname(d: &Value) -> String {
    match &d["name"] {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

fn fetch_devices(c: &Cfg) -> Vec<Value> {
    let Ok(body) = post(c, "/api/template", json!({ "template": DEVICE_TEMPLATE })) else { return vec![] };
    let mut v: Vec<Value> = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|x| x.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| !dname(d).is_empty())
        .collect();
    v.sort_by_key(|d| dname(d).to_lowercase());
    v
}

fn device_subtitle(d: &Value) -> String {
    let blank = |x: &Value| x.is_null() || x.as_str() == Some("");
    let model: Vec<String> = [&d["manufacturer"], &d["model"]]
        .iter()
        .filter(|x| !blank(x))
        .map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()))
        .collect();
    let n = d["entities"].as_array().map(|a| a.len()).unwrap_or(0);
    let area = if blank(&d["area"]) { "No area".to_string() } else { d["area"].as_str().unwrap_or("").to_string() };
    let mut parts = vec![area];
    if !model.is_empty() {
        parts.push(model.join(" "));
    }
    parts.push(format!("{n} {}", if n == 1 { "entity" } else { "entities" }));
    parts.join(" · ")
}

fn devices_list(c: &Cfg, query: &str) -> Value {
    let query = query.trim();
    let devices = fetch_devices(c);
    let items: Vec<Value> = match query.split_once(SEP) {
        Some((nm, tail)) => match device_match(&devices, nm.trim()) {
            Some(d) => device_menu(c, d, tail),
            None => vec![],
        },
        None => {
            let mut freq: HashMap<String, usize> = HashMap::new();
            for d in &devices {
                *freq.entry(dname(d).to_lowercase()).or_default() += 1;
            }
            let words: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
            devices
                .iter()
                .filter(|d| {
                    let hay = [dname(d), s(d, &["area"]).into(), s(d, &["manufacturer"]).into(), s(d, &["model"]).into()]
                        .join(" ")
                        .to_lowercase();
                    words.iter().all(|w| hay.contains(w))
                })
                .map(|d| device_item(c, d, freq.get(&dname(d).to_lowercase()).copied().unwrap_or(0) > 1))
                .collect()
        }
    };
    let items = if items.is_empty() {
        vec![json!({ "title": "No matching devices", "subtitle": "ha devices <name, area, manufacturer or model>", "valid": false })]
    } else {
        items
    };
    json!({ "items": items })
}

fn device_match<'a>(devices: &'a [Value], label: &str) -> Option<&'a Value> {
    // "<name> [<8-hex id prefix>]" for duplicate names
    if let Some(open) = label.rfind(" [") {
        let tag = &label[open + 2..];
        if tag.len() == 9 && tag.ends_with(']') && tag[..8].chars().all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()) {
            let prefix = &tag[..8];
            return devices.iter().find(|d| s(d, &["id"]).starts_with(prefix));
        }
    }
    let n = label.to_lowercase();
    devices
        .iter()
        .filter(|d| dname(d).to_lowercase() == n)
        .max_by_key(|d| d["entities"].as_array().map(|a| a.len()).unwrap_or(0))
}

fn device_item(c: &Cfg, d: &Value, duplicate: bool) -> Value {
    let id = s(d, &["id"]);
    let page = device_url(c, id);
    let label = if duplicate { format!("{} [{}]", dname(d), &id[..id.len().min(8)]) } else { dname(d) };
    json!({
        "uid": format!("device.{id}"),
        "title": dname(d),
        "subtitle": device_subtitle(d),
        "valid": false,
        "autocomplete": format!("devices {label} {SEP} "),
        "quicklookurl": page,
        "icon": { "path": "icon.png" },
        "mods": {
            "cmd": { "valid": true, "arg": format!("device:{id} open"), "subtitle": "Open device page in browser" },
            "alt": { "valid": true, "arg": page, "subtitle": "Open device page in browser" }
        }
    })
}

fn device_menu(c: &Cfg, d: &Value, filter: &str) -> Vec<Value> {
    let id = s(d, &["id"]);
    let page = device_url(c, id);
    let open = json!({
        "uid": format!("device.{id}.open"),
        "title": format!("Open {} in browser", dname(d)),
        "subtitle": device_subtitle(d),
        "arg": format!("device:{id} open"),
        "quicklookurl": page,
        "icon": { "path": "icon.png" },
        "mods": { "alt": { "valid": true, "arg": page, "subtitle": "Open device page in browser" } }
    });
    let ids: HashSet<&str> = d["entities"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).collect();
    let words: Vec<String> = filter.to_lowercase().split_whitespace().map(str::to_string).collect();
    let mut ents: Vec<Value> = states(c)
        .into_iter()
        .filter(|e| {
            let eid = s(e, &["entity_id"]);
            let hay = format!("{eid} {}", name(e)).to_lowercase();
            ids.contains(eid) && words.iter().all(|w| hay.contains(w))
        })
        .collect();
    ents.sort_by(|a, b| s(a, &["entity_id"]).cmp(s(b, &["entity_id"])));
    let mut out = vec![open];
    out.extend(entity_items(&ents, c, None, None));
    out
}

// ---------------------------------------------------------------- todo lists

/// todo entity feature bit: TodoListEntityFeature.CREATE_TODO_ITEM
const TODO_CREATE: i64 = 1;

fn todo_lists(c: &Cfg) -> Vec<Value> {
    let excl = excluded();
    let mut v: Vec<Value> = states(c)
        .into_iter()
        .filter(|e| {
            let id = s(e, &["entity_id"]);
            id.starts_with("todo.") && !excl.iter().any(|p| if p.contains('*') { wildcard_match(p, id) } else { p == id })
        })
        .collect();
    v.sort_by_key(|e| name(e).to_lowercase());
    v
}

fn todo_items_of(c: &Cfg, id: &str) -> Result<Vec<Value>, String> {
    let body = post(c, "/api/services/todo/get_items?return_response", json!({ "entity_id": id }))?;
    let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    Ok(v["service_response"][id]["items"].as_array().cloned().unwrap_or_default())
}

/// `ha todo` lists the to-do lists (or the items when there is only one);
/// `ha todo <list> [words]` shows that list's items, open ones first.
fn todo_list(c: &Cfg, query: &str) -> Value {
    let query = query.trim();
    let lists = todo_lists(c);
    let picked = match_by_name(&lists, query, |_| true).or_else(|| (lists.len() == 1).then(|| (lists[0].clone(), query.to_string())));
    let items: Vec<Value> = match picked {
        Some((list, tail)) => todo_items(c, &list, &tail),
        None => {
            let q = query.to_lowercase();
            lists
                .iter()
                .filter(|l| name(l).to_lowercase().contains(&q))
                .map(|l| {
                    let n = name(l);
                    let open = state_str(l);
                    let item = json!({ "uid": s(l, &["entity_id"]), "title": n, "valid": false,
                        "subtitle": format!("{open} to do  ·  ↩ show items"), "autocomplete": format!("todo {n} "),
                        "icon": icon("todo", "") });
                    with_browser_mod(item, c, l)
                })
                .collect()
        }
    };
    let items = if items.is_empty() {
        vec![json!({ "title": "No matching to-do lists", "subtitle": "ha todo <list name>", "valid": false, "icon": icon("todo", "") })]
    } else {
        items
    };
    json!({ "items": items })
}

fn todo_items(c: &Cfg, list: &Value, filter: &str) -> Vec<Value> {
    let id = s(list, &["entity_id"]);
    let ln = name(list);
    let mut entries = match todo_items_of(c, id) {
        Ok(v) => v,
        Err(e) => return vec![json!({ "title": format!("Could not load {ln}"), "subtitle": e, "valid": false, "icon": icon("todo", "") })],
    };
    let words: Vec<String> = filter.to_lowercase().split_whitespace().map(str::to_string).collect();
    entries.retain(|t| {
        let hay = format!("{} {}", s(t, &["summary"]), s(t, &["description"])).to_lowercase();
        words.iter().all(|w| hay.contains(w))
    });
    // open items first (by due date, undated last), then completed; stable keeps HA's order otherwise
    entries.sort_by_key(|t| {
        let due = s(t, &["due"]);
        (s(t, &["status"]) == "completed", due.is_empty(), due.to_string())
    });
    let mut out: Vec<Value> = entries
        .iter()
        .map(|t| {
            let done = s(t, &["status"]) == "completed";
            let mut sub: Vec<String> = vec![if done { "✓ Done · ↩ mark not done".into() } else { "↩ mark done".into() }];
            if !s(t, &["due"]).is_empty() {
                sub.push(format!("Due {}", s(t, &["due"]).replace('T', " ")));
            }
            let desc = s(t, &["description"]).split_whitespace().collect::<Vec<_>>().join(" ");
            if !desc.is_empty() {
                let short: String = desc.chars().take(60).collect();
                sub.push(if short.len() < desc.len() { format!("{short}…") } else { short });
            }
            let item = json!({
                "uid": format!("{id}.{}", s(t, &["uid"])),
                "title": s(t, &["summary"]),
                "subtitle": sub.join("  ·  "),
                "arg": format!("{id} {} {}", if done { "todo_undo" } else { "todo_done" }, s(t, &["uid"])),
                "autocomplete": format!("todo {ln} {}", s(t, &["summary"])),
                "icon": icon("todo", if done { "completed" } else { "needs_action" }),
            });
            with_browser_mod(item, c, list)
        })
        .collect();
    let can_add = list["attributes"]["supported_features"].as_i64().unwrap_or(0) & TODO_CREATE != 0;
    if can_add && !filter.trim().is_empty() {
        let text = filter.trim();
        out.push(json!({ "uid": format!("{id}.add"), "title": format!("Add “{text}”"), "subtitle": format!("New item in {ln}"),
            "arg": format!("{id} todo_add {text}"), "autocomplete": format!("todo {ln} {text}"), "icon": icon("todo", "needs_action") }));
    }
    if out.is_empty() {
        out.push(json!({ "title": format!("{ln}: nothing to do"), "subtitle": if can_add { "Type an item to add it" } else { "" },
            "valid": false, "autocomplete": format!("todo {ln} "), "icon": icon("todo", "completed") }));
    }
    out
}

fn todo_action(c: &Cfg, id: &str, action: &str, arg: &str) -> String {
    let list = state_of(c, id);
    let ln = if name(&list).is_empty() { id.to_string() } else { name(&list) };
    let (path, body, done) = match action {
        "todo_add" => ("/api/services/todo/add_item", json!({ "entity_id": id, "item": arg }), format!("Added “{arg}” to {ln}")),
        "todo_undo" => ("/api/services/todo/update_item", json!({ "entity_id": id, "item": arg, "status": "needs_action" }), format!("Marked not done in {ln}")),
        _ => ("/api/services/todo/update_item", json!({ "entity_id": id, "item": arg, "status": "completed" }), format!("✓ Done in {ln}")),
    };
    match post(c, path, body) {
        Ok(_) => {
            reopen(&format!("todo {ln} "));
            done
        }
        Err(e) => format!("Error updating {ln}: {e}"),
    }
}

/// Bring Alfred back to `ha <query>` via the workflow's `open` external trigger (only when run by Alfred).
fn reopen(query: &str) {
    let Ok(bundle) = std::env::var("alfred_workflow_bundleid") else { return };
    let script = format!(
        "tell application id \"com.runningwithcrayons.Alfred\" to run trigger \"open\" in workflow \"{}\" with argument \"{}\"",
        bundle.replace('"', ""),
        query.replace('\\', "").replace('"', "")
    );
    let _ = Command::new("/usr/bin/osascript").args(["-e", &script]).spawn();
}

// ---------------------------------------------------------------- control

fn open_url(url: &str, what: &str) -> String {
    match Command::new("/usr/bin/open").arg(url).output() {
        Ok(o) if o.status.success() => format!("Opened {what} in browser"),
        Ok(o) => format!("Error opening {url}: {}", String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => format!("Error opening {url}: {e}"),
    }
}

pub fn control(arg: &str) -> String {
    let c = match cfg() {
        Ok(c) => c,
        Err(e) => return e,
    };
    let w: Vec<&str> = arg.split_whitespace().collect();
    match w.as_slice() {
        [id, attr @ ("brightness" | "color"), value, ..] => set_light(&c, id, attr, value),
        [target, "open"] => {
            if let Some(dev) = target.strip_prefix("device:") {
                open_url(&device_url(&c, dev), "device page")
            } else {
                let (url, _) = entity_url(&c, &state_of(&c, target));
                open_url(&url, target)
            }
        }
        [id, action] if id.starts_with("automation.") && AUTOMATION_ACTIONS.contains(action) => automation_action(&c, id, action),
        [id, action @ ("todo_done" | "todo_undo" | "todo_add"), rest @ ..] if id.starts_with("todo.") => {
            todo_action(&c, id, action, &rest.join(" "))
        }
        [id, rest @ ..] => set_entity_state(&c, id, rest.first().copied()),
        [] => "Usage: ha control <entity_id> [brightness]".into(),
    }
}

fn set_entity_state(c: &Cfg, id: &str, brightness: Option<&str>) -> String {
    let service = domain(id);
    let action = if service == "button" || service == "input_button" {
        "press"
    } else if service == "script" {
        // turn_on always runs it; toggle would stop a script that is still running
        "turn_on"
    } else if service == "lock" {
        if state_str(&state_of(c, id)) == "locked" { "unlock" } else { "lock" }
    } else if brightness.is_none() {
        "toggle"
    } else {
        "turn_on"
    };
    let mut body = Map::new();
    body.insert("entity_id".into(), json!(id));
    if let Some(b) = brightness.filter(|_| id.starts_with("light")) {
        body.insert("brightness".into(), json!(b));
    }
    let (done, doing) = match action {
        "press" => ("Pressed", "pressing"),
        "turn_on" if service == "script" => ("Ran", "running"),
        "lock" => ("Locked", "locking"),
        "unlock" => ("Unlocked", "unlocking"),
        _ => ("Toggled", "toggling"),
    };
    match post(c, &format!("/api/services/{service}/{action}"), Value::Object(body)) {
        Ok(_) => format!("{done} {service} successfully!"),
        Err(e) => format!("Error {doing} {service}: {e}"),
    }
}

fn set_light(c: &Cfg, id: &str, attr: &str, value: &str) -> String {
    let (body, what) = if attr == "brightness" {
        let pct: i64 = value.parse().unwrap_or(0);
        (json!({ "entity_id": id, "brightness_pct": pct }), format!("brightness to {pct}%"))
    } else {
        let body = match white_kelvin(value) {
            Some(k) => json!({ "entity_id": id, "color_temp_kelvin": k }),
            None => json!({ "entity_id": id, "color_name": value }),
        };
        (body, format!("color to {}", value.replace('_', " ")))
    };
    match post(c, "/api/services/light/turn_on", body) {
        Ok(_) => format!("Set light {what}"),
        Err(e) => format!("Error setting light {what}: {e}"),
    }
}

fn automation_action(c: &Cfg, id: &str, action: &str) -> String {
    if action == "edit" || action == "traces" {
        let e = state_of(c, id);
        let url = match (action, config_id(&e)) {
            ("traces", Some(cid)) => format!("{}/config/automation/trace/{}", base(c), form_encode(&cid)),
            _ => entity_url(c, &e).0,
        };
        return match Command::new("/usr/bin/open").arg(&url).output() {
            Ok(o) if o.status.success() => format!("Opened {id} {}", if action == "traces" { "traces" } else { "in browser" }),
            Ok(o) => format!("Error opening {url}: {}", String::from_utf8_lossy(&o.stderr).trim()),
            Err(e) => format!("Error opening {url}: {e}"),
        };
    }
    let (service, skip, done) = match action {
        "turn_on" => ("turn_on", None, "Enabled"),
        "turn_off" => ("turn_off", None, "Disabled"),
        "trigger" => ("trigger", Some(true), "Ran"),
        _ => ("trigger", Some(false), "Triggered (conditions checked)"),
    };
    let mut body = json!({ "entity_id": id });
    if let Some(sk) = skip {
        body["skip_condition"] = json!(sk);
    }
    match post(c, &format!("/api/services/automation/{service}"), body) {
        Ok(_) => format!("{done} {id}"),
        Err(e) => format!("Error running automation.{service} on {id}: {e}"),
    }
}

/// Browser URL for the entity whose friendly name (or entity id) best matches `query`:
/// exact name first, then the shortest name containing every query word.
pub fn url_for_name(c: &Cfg, query: &str) -> Option<(String, String)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let all = states(c);
    let words: Vec<&str> = q.split_whitespace().collect();
    let hit = all
        .iter()
        .find(|e| name(e).to_lowercase() == q || s(e, &["entity_id"]) == q)
        .or_else(|| {
            all.iter()
                .filter(|e| {
                    let n = name(e).to_lowercase();
                    !n.is_empty() && words.iter().all(|w| n.contains(w))
                })
                // whole-word matches first ("kitchen light" ≠ "kitchen nightlight"), then shortest
                .min_by_key(|e| {
                    let n = name(e).to_lowercase();
                    let nw: Vec<&str> = n.split_whitespace().collect();
                    (!words.iter().all(|w| nw.contains(w)), n.chars().count())
                })
        })?;
    Some((entity_url(c, hit).0, name(hit)))
}

/// Browser URL for an exact entity id: scripts/automations open their editor,
/// entities that belong to a device open the device page, others more-info.
pub fn url_for_entity_id(c: &Cfg, entity_id: &str) -> Option<(String, String)> {
    let e = get(c, &format!("/api/states/{entity_id}")).ok()?;
    let label = Some(name(&e)).filter(|n| !n.is_empty()).unwrap_or_else(|| entity_id.to_string());
    if entity_id.starts_with("script.") || entity_id.starts_with("automation.") || entity_id.starts_with("todo.") {
        return Some((entity_url(c, &e).0, label));
    }
    let tpl = format!(
        "{{% set d = device_id('{entity_id}') %}}{{{{ d ~ '|' ~ (device_attr(d, 'name_by_user') or device_attr(d, 'name') or '') if d else '' }}}}"
    );
    let dev = post(c, "/api/template", json!({ "template": tpl })).unwrap_or_default();
    match dev.trim().split_once('|') {
        Some((id, dname)) if !id.is_empty() => Some((
            format!("{}/config/devices/device/{}", base(c), form_encode(id)),
            if dname.is_empty() { label } else { dname.to_string() },
        )),
        _ => Some((entity_url(c, &e).0, label)),
    }
}

/// Best real entity for a guessed id like `camera.garden` (Assist may guess ids of
/// entities it can't see): same domain whose id or name contains every word of the
/// object id, shortest first; then any entity by name.
pub fn url_for_guessed_id(c: &Cfg, guess: &str) -> Option<(String, String)> {
    let (dom, obj) = guess.split_once('.')?;
    let words: Vec<String> = obj.split('_').filter(|w| !w.is_empty()).map(str::to_string).collect();
    let all = states(c);
    let hit = all
        .iter()
        .filter(|e| s(e, &["entity_id"]).starts_with(&format!("{dom}.")))
        .filter(|e| {
            let hay = format!("{} {}", s(e, &["entity_id"]), name(e).to_lowercase());
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .min_by_key(|e| s(e, &["entity_id"]).len());
    match hit {
        Some(e) => url_for_entity_id(c, s(e, &["entity_id"])),
        None => url_for_name(c, &words.join(" ")),
    }
}
