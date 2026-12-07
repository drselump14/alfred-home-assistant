//! `hass` — Home Assistant Assist helper for an Alfred 6 workflow.
//!
//! Subcommands (all print JSON on stdout):
//!   sf <query>        Alfred Script Filter items with autocompletion
//!   init [query]      alfredui preload: render transcript + suggestions; non-empty query is queued for `ask`
//!   suggest <query>   alfredui: recompute suggestion list for the typed text
//!   nav up|down       alfredui: move the highlighted suggestion
//!   complete <query>  alfredui: replace query with highlighted (or top) suggestion
//!   pick <cmd>        alfredui: suggestion clicked -> put it in the query field
//!   submit <query>    alfredui: queue query (or highlighted suggestion), render pending bubble
//!   ask               alfredui (async): send queued text to Assist, render answer
//!   reset             alfredui: start a new conversation
//!   refresh           fetch entities/areas from Home Assistant into the cache

mod cli;
mod entities;
mod open;
mod restart;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CACHE_TTL: u64 = 600; // seconds before entity cache is refreshed in background
const IDLE_RESET: u64 = 1800; // seconds of inactivity before a fresh conversation starts
const MAX_SUGG: usize = 8;
const MAX_TURNS: usize = 60;

// ---------------------------------------------------------------- utils

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .or_else(|| workflow_config().get(name).cloned())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// alfredui scripts don't receive workflow configuration variables, so read
/// them ourselves: info.plist defaults overlaid with prefs.plist (user values).
/// The binary lives at <workflow>/assist.alfredui/bin/hass.
fn workflow_config() -> &'static HashMap<String, String> {
    static CFG: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    CFG.get_or_init(|| {
        let mut m = HashMap::new();
        // canonicalize: the terminal `ha` is a symlink to this binary
        let Some(wf) = env::current_exe().ok().and_then(|e| fs::canonicalize(e).ok()).and_then(|e| e.ancestors().nth(3).map(PathBuf::from)) else {
            return m;
        };
        let plist = |f: &str| -> Value {
            Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-"])
                .arg(wf.join(f))
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice(&o.stdout).ok())
                .unwrap_or(Value::Null)
        };
        for c in plist("info.plist")["userconfigurationconfig"].as_array().into_iter().flatten() {
            if let (Some(k), Some(v)) = (c["variable"].as_str(), c["config"]["default"].as_str()) {
                m.insert(k.to_string(), v.to_string());
            }
        }
        if let Value::Object(o) = plist("prefs.plist") {
            for (k, v) in o {
                if let Some(v) = v.as_str() {
                    m.insert(k, v.to_string());
                }
            }
        }
        m
    })
}

fn data_dir() -> PathBuf {
    // only trust Alfred's data dir when running as this workflow (other
    // workflows may call `ha` and pass their own)
    let ours = env::var("alfred_workflow_bundleid").map(|b| b == "com.cakmet14.alfred-ha").unwrap_or(false);
    let dir = env::var("alfred_workflow_data").ok().filter(|_| ours).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env::var("HOME").unwrap_or_default())
            .join("Library/Application Support/Alfred/Workflow Data/com.cakmet14.alfred-ha")
    });
    let _ = fs::create_dir_all(&dir);
    dir
}

fn load<T: for<'de> Deserialize<'de> + Default>(name: &str) -> T {
    fs::read(data_dir().join(name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save<T: Serialize>(name: &str, v: &T) {
    let path = data_dir().join(name);
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if let Ok(b) = serde_json::to_vec(v) {
        if fs::write(&tmp, b).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

// ---------------------------------------------------------------- config / HTTP

#[derive(Clone)]
struct Cfg {
    url: String,
    token: String,
    agent: Option<String>,
    lang: Option<String>,
}

// ---- settings chosen via "as :url" / "as :agent" override workflow config

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    url: Option<String>,
    agent: Option<String>,
}

fn ha_url() -> Option<String> {
    let s: Settings = load("settings.json");
    s.url.or_else(|| var("ha_url")).map(|u| u.trim_end_matches('/').to_string())
}

/// Open Home Assistant (optionally a sub-path like /config/automation) in the default browser.
fn open_in_browser(path: &str) -> Result<String, String> {
    let base = ha_url().ok_or("Home Assistant URL not set (ha:url)")?;
    let path = path.trim();
    let url = if path.is_empty() { base } else { format!("{base}/{}", path.trim_start_matches('/')) };
    Command::new("/usr/bin/open").arg(&url).status().map_err(|e| e.to_string())?;
    Ok(url)
}

fn ha_agent() -> Option<String> {
    let s: Settings = load("settings.json");
    s.agent.or_else(|| var("ha_agent_id"))
}

fn token_service() -> String {
    var("ha_keychain_service").unwrap_or_else(|| "alfred-ha".into())
}

fn token() -> Result<String, String> {
    match var("ha_token") {
        Some(r) if r.starts_with("op://") => op_read(&r),
        Some(t) => Ok(t),
        None => {
            let service = token_service();
            let out = Command::new("/usr/bin/security")
                .args(["find-generic-password", "-s", &service, "-w"])
                .output()
                .map_err(|e| e.to_string())?;
            let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if t.is_empty() {
                Err("No token: run “ha:token” in Alfred".into())
            } else {
                Ok(t)
            }
        }
    }
}

fn cfg() -> Result<Cfg, String> {
    let url = ha_url().ok_or("No Home Assistant URL: run “ha:url” in Alfred")?;
    Ok(Cfg { url, token: token()?, agent: ha_agent(), lang: var("ha_language") })
}

fn agents() -> Result<Vec<(String, String, bool)>, String> {
    let c = cfg()?;
    let states: Vec<Value> = agent(10)
        .get(&format!("{}/api/states", c.url))
        .set("Authorization", &format!("Bearer {}", c.token))
        .call()
        .map_err(http_err)?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(states
        .iter()
        .filter_map(|s| {
            let id = s["entity_id"].as_str()?;
            id.starts_with("conversation.").then(|| {
                (
                    id.to_string(),
                    s["attributes"]["friendly_name"].as_str().unwrap_or(id).to_string(),
                    s["attributes"]["supported_features"].as_i64().unwrap_or(0) & 1 == 1,
                )
            })
        })
        .collect())
}

/// Entity-browser items, tagged so the workflow routes ↩ / ⌘↩ to `action control`.
fn browse_items(query: &str) -> Value {
    let mut v = entities::list(Some(query));
    if let Some(items) = v["items"].as_array_mut() {
        for it in items {
            it["variables"] = json!({ "action": "control" });
            if it["mods"]["cmd"].is_object() {
                it["mods"]["cmd"]["variables"] = json!({ "action": "control" });
            }
        }
    }
    v
}

fn cmd_items(cmd: &str, prefix: &str) -> Value {
    let (name, rest) = cmd.split_once(' ').map(|(a, b)| (a, b.trim())).unwrap_or((cmd, ""));
    let kw = var("keyword").unwrap_or_else(|| "ha".into());
    let it = |title: &str, sub: &str, action: &str, arg: &str, ac: &str| {
        let ac = format!("{prefix}{}", ac.trim_start_matches(':'));
        let title = match title.strip_prefix(':') {
            Some(t) => format!("{kw}:{t}"),
            None => title.to_string(),
        };
        json!({ "title": title, "subtitle": sub, "arg": arg, "autocomplete": ac, "valid": !action.is_empty(),
                "variables": { "action": action } })
    };
    let mut items = Vec::new();
    match name {
        "token" => {
            if !rest.is_empty() {
                let masked = format!("{}… ({} chars)", rest.chars().take(4).collect::<String>(), rest.chars().count());
                items.push(it("Save typed token", &format!("{masked} → Keychain “{}”", token_service()), "settoken", rest, ":token "));
            }
            items.push(it("Save token from clipboard", &format!("Long-lived token → Keychain “{}”, then clears the clipboard", token_service()), "settoken-clipboard", "", ":token "));
            if var("ha_token").is_some() {
                items.push(it("Note: workflow “Token” field is set", "It takes priority over Keychain — clear it in Configure Workflow", "", "", ":token "));
            }
        }
        "url" => {
            let cur = ha_url().unwrap_or_default();
            if rest.starts_with("http://") || rest.starts_with("https://") {
                items.push(it(&format!("Use {rest}"), "Set Home Assistant URL (include port, e.g. :8123)", "seturl", rest, &format!(":url {rest}")));
            } else {
                items.push(it("Type the Home Assistant URL", "e.g. :url https://homeassistant.local:8123", "", "", ":url https://"));
            }
            if !cur.is_empty() {
                items.push(it(&format!("✓ Current: {cur}"), "", "", "", &format!(":url {cur}")));
            }
        }
        "agent" => {
            let cur = ha_agent().unwrap_or_default();
            match agents() {
                Ok(list) => {
                    for (id, nm, control) in list {
                        if !rest.is_empty() && !format!("{id} {nm}").to_lowercase().contains(&rest.to_lowercase()) {
                            continue;
                        }
                        let mark = if id == cur { "✓ " } else { "" };
                        let sub = format!("{id}  ·  {}", if control { "can control devices" } else { "chat only — no device control" });
                        items.push(it(&format!("{mark}{nm}"), &sub, "setagent", &id, &format!(":agent {nm}")));
                    }
                }
                Err(e) => items.push(it("Couldn't list agents", &e, "", "", ":agent ")),
            }
        }
        _ => {
            let tok = match token() {
                Ok(t) if t.len() > 4 => format!("token …{}", &t[t.len() - 4..]),
                _ => "no token".into(),
            };
            items.push(it(
                &format!("{}  ·  {}", ha_url().unwrap_or("no URL".into()), ha_agent().unwrap_or("default agent".into())),
                &tok, "", "", ":status"));
            items.push(it(":token", "Set the long-lived access token (Keychain)", "", "", ":token "));
            items.push(it(":url", "Set the Home Assistant URL", "", "", ":url "));
            items.push(it(":agent", "Choose the conversation agent (e.g. DeepSeek)", "", "", ":agent "));
            items.push(it(":refresh", "Reload entities and areas now", "refresh", "", ":refresh"));
        }
    }
    json!({ "items": items })
}

fn set_token(t: &str) -> Result<String, String> {
    let t = t.trim();
    if t.len() < 20 {
        return Err("That doesn't look like a Home Assistant token".into());
    }
    let svc = token_service();
    let ok = Command::new("/usr/bin/security")
        .args(["add-generic-password", "-U", "-s", &svc, "-a", "token", "-w", t])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return Err("Keychain write failed".into());
    }
    let _ = fs::remove_file(data_dir().join("entities.json"));
    Ok(format!("Token saved to Keychain “{svc}” (…{})", &t[t.len() - 4..]))
}

fn cmd_action(action: &str, arg: &str) -> String {
    let mut s: Settings = load("settings.json");
    let r = match action {
        "settoken" => set_token(arg),
        "settoken-clipboard" => match Command::new("/usr/bin/pbpaste").output() {
            Ok(o) => {
                let r = set_token(&String::from_utf8_lossy(&o.stdout));
                if r.is_ok() {
                    let _ = Command::new("/bin/sh").args(["-c", "pbcopy </dev/null"]).status();
                }
                r
            }
            Err(e) => Err(e.to_string()),
        },
        "seturl" => {
            s.url = Some(arg.trim().trim_end_matches('/').to_string());
            save("settings.json", &s);
            let _ = fs::remove_file(data_dir().join("entities.json"));
            refresh().map(|c| format!("URL set · loaded {} entities", c.entities.len())).or_else(|e| Ok(format!("URL set, but: {e}")))
        }
        "setagent" => {
            s.agent = Some(arg.trim().to_string());
            save("settings.json", &s);
            save("convo.json", &Convo::default()); // conversation ids are per agent
            Ok(format!("Agent: {}", arg.trim()))
        }
        "refresh" => refresh().map(|c| format!("Loaded {} entities, {} areas", c.entities.len(), c.areas.len())),
        "control" => Ok(entities::control(arg)),
        other => Err(format!("Unknown action {other}")),
    };
    r.unwrap_or_else(|e| format!("⚠️ {e}"))
}

/// Resolve a 1Password secret reference with the `op` CLI (desktop-app integration).
fn op_read(reference: &str) -> Result<String, String> {
    let op = ["/opt/homebrew/bin/op", "/usr/local/bin/op"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or("op");
    let out = Command::new(op)
        .args(["read", "--no-newline", reference])
        .output()
        .map_err(|e| format!("1Password CLI not runnable: {e}"))?;
    if !out.status.success() {
        return Err(format!("op read failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn agent(timeout: u64) -> ureq::Agent {
    use std::net::ToSocketAddrs;
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout))
        .timeout_connect(Duration::from_secs(4))
        // Prefer IPv4: IPv6 is broken on some networks and ureq doesn't fall back.
        .resolver(|addr: &str| {
            let mut v: Vec<std::net::SocketAddr> = addr.to_socket_addrs()?.collect();
            v.sort_by_key(|a| a.is_ipv6());
            Ok(v)
        })
        .build()
}

fn http_err(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, r) => {
            let body = r.into_string().unwrap_or_default();
            format!("HTTP {code}: {}", body.chars().take(200).collect::<String>())
        }
        ureq::Error::Transport(t) => format!("Connection failed: {t}"),
    }
}

// ---------------------------------------------------------------- entity cache

#[derive(Serialize, Deserialize, Default, Clone)]
struct Ent {
    id: String,
    name: String,
    domain: String,
    state: String,
    unit: String,
    area: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Cache {
    fetched: u64,
    entities: Vec<Ent>,
    areas: Vec<String>,
}

const DOMAINS: &[&str] = &[
    "light", "switch", "fan", "input_boolean", "humidifier", "cover", "valve", "lock", "climate",
    "media_player", "scene", "script", "sensor", "binary_sensor", "vacuum", "weather",
];

const AREA_TEMPLATE: &str = r#"[{% for a in areas() %}{{ {"n": area_name(a), "e": area_entities(a)} | tojson }}{% if not loop.last %},{% endif %}{% endfor %}]"#;

fn refresh() -> Result<Cache, String> {
    let c = cfg()?;
    let ag = agent(15);
    let auth = format!("Bearer {}", c.token);
    let states: Vec<Value> = ag
        .get(&format!("{}/api/states", c.url))
        .set("Authorization", &auth)
        .call()
        .map_err(http_err)?
        .into_json()
        .map_err(|e| e.to_string())?;

    // Areas are optional: a failing template must not break completion.
    let mut area_of: HashMap<String, String> = HashMap::new();
    let mut areas = Vec::new();
    if let Ok(r) = ag
        .post(&format!("{}/api/template", c.url))
        .set("Authorization", &auth)
        .send_json(json!({ "template": AREA_TEMPLATE }))
    {
        let body = r.into_string().unwrap_or_default();
        if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&body) {
            for a in list {
                let name = a["n"].as_str().unwrap_or_default().to_string();
                if name.is_empty() {
                    continue;
                }
                for e in a["e"].as_array().into_iter().flatten() {
                    if let Some(id) = e.as_str() {
                        area_of.insert(id.to_string(), name.clone());
                    }
                }
                areas.push(name);
            }
        }
    }

    let mut entities = Vec::new();
    for s in states {
        let id = s["entity_id"].as_str().unwrap_or_default().to_string();
        let domain = id.split('.').next().unwrap_or_default().to_string();
        if !DOMAINS.contains(&domain.as_str()) {
            continue;
        }
        let attrs = &s["attributes"];
        let name = attrs["friendly_name"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| id.split('.').nth(1).unwrap_or_default().replace('_', " "));
        entities.push(Ent {
            area: area_of.get(&id).cloned().unwrap_or_default(),
            state: s["state"].as_str().unwrap_or_default().to_string(),
            unit: attrs["unit_of_measurement"].as_str().unwrap_or_default().to_string(),
            name,
            domain,
            id,
        });
    }
    let cache = Cache { fetched: now(), entities, areas };
    save("entities.json", &cache);
    Ok(cache)
}

/// Load cache; fetch synchronously when absent, in the background when stale.
fn cache() -> Result<Cache, String> {
    let c: Cache = load("entities.json");
    if c.fetched == 0 {
        return refresh();
    }
    if now() - c.fetched > CACHE_TTL {
        let lock = data_dir().join("refresh.lock");
        let recent = fs::metadata(&lock)
            .and_then(|m| m.modified())
            .map(|t| t.elapsed().map(|e| e.as_secs() < 60).unwrap_or(false))
            .unwrap_or(false);
        if !recent {
            let _ = fs::write(&lock, b"");
            if let Ok(exe) = env::current_exe() {
                let _ = Command::new(exe)
                    .arg("refresh")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }
    }
    Ok(c)
}

// ---------------------------------------------------------------- history

#[derive(Serialize, Deserialize, Default, Clone)]
struct Hist {
    count: u32,
    last: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct History {
    cmds: HashMap<String, Hist>,
}

fn remember(cmd: &str) {
    let mut h: History = load("history.json");
    let e = h.cmds.entry(cmd.to_string()).or_default();
    e.count += 1;
    e.last = now();
    if h.cmds.len() > 500 {
        let mut v: Vec<_> = h.cmds.into_iter().collect();
        v.sort_by(|a, b| b.1.last.cmp(&a.1.last));
        v.truncate(400);
        h.cmds = v.into_iter().collect();
    }
    save("history.json", &h);
}

// ---------------------------------------------------------------- suggestions

#[derive(Serialize, Deserialize, Clone, Default)]
struct Sugg {
    text: String,
    sub: String,
    icon: String,
    #[serde(skip)]
    pen: i64,
}

fn icon_for(domain: &str) -> &'static str {
    match domain {
        "light" => "lightbulb",
        "switch" | "input_boolean" => "power",
        "fan" => "fan",
        "cover" | "valve" => "blinds.horizontal.closed",
        "lock" => "lock",
        "climate" | "temperature" => "thermometer.medium",
        "media_player" => "play.rectangle",
        "scene" => "sparkles",
        "script" => "scroll",
        "sensor" => "gauge.with.dots.needle.33percent",
        "binary_sensor" => "sensor",
        "vacuum" => "circle.dashed",
        "weather" => "cloud.sun",
        "humidifier" => "humidity",
        "history" => "clock.arrow.circlepath",
        "area" => "square.split.bottomrightquarter",
        _ => "text.bubble",
    }
}

fn entity_templates(e: &Ent) -> Vec<String> {
    let n = &e.name;
    match e.domain.as_str() {
        "light" => vec![
            format!("turn on {n}"),
            format!("turn off {n}"),
            format!("set {n} brightness to 50%"),
        ],
        "switch" | "fan" | "input_boolean" | "humidifier" => {
            vec![format!("turn on {n}"), format!("turn off {n}")]
        }
        "cover" | "valve" => vec![format!("open {n}"), format!("close {n}")],
        "lock" => vec![format!("lock {n}"), format!("unlock {n}")],
        "climate" => vec![format!("set {n} to 22 degrees")],
        "media_player" => vec![
            format!("pause {n}"),
            format!("resume {n}"),
            format!("next track on {n}"),
            format!("set {n} volume to 50%"),
        ],
        "scene" => vec![format!("activate {n}")],
        "script" => vec![format!("run {n}")],
        "sensor" => vec![format!("what is {n}")],
        "binary_sensor" => vec![format!("is {n} on")],
        "vacuum" => vec![format!("start {n}"), format!("return {n} to base")],
        _ => vec![],
    }
}

fn candidates(c: &Cache) -> Vec<Sugg> {
    let mut out = Vec::new();
    let mut area_domains: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut has_weather = false;
    for e in &c.entities {
        if !e.area.is_empty() {
            area_domains.entry(&e.area).or_default().insert(&e.domain);
        }
        if e.domain == "weather" {
            has_weather = true;
        }
        let state = if e.unit.is_empty() { e.state.clone() } else { format!("{} {}", e.state, e.unit) };
        let mut sub = format!("{}  ·  {}", e.domain, state);
        if !e.area.is_empty() {
            sub.push_str(&format!("  ·  {}", e.area));
        }
        for (i, t) in entity_templates(e).into_iter().enumerate() {
            out.push(Sugg { text: t, sub: sub.clone(), icon: icon_for(&e.domain).into(), pen: i as i64 * 3 });
        }
    }
    for a in &c.areas {
        let doms = area_domains.get(a.as_str());
        let has = |d: &str| doms.map(|s| s.contains(d)).unwrap_or(false);
        let area_sub = format!("area  ·  {a}");
        let mut push = |t: String| out.push(Sugg { text: t, sub: area_sub.clone(), icon: icon_for("area").into(), pen: 0 });
        if has("light") {
            push(format!("turn on the lights in {a}"));
            push(format!("turn off the lights in {a}"));
        }
        if has("cover") {
            push(format!("open the blinds in {a}"));
            push(format!("close the blinds in {a}"));
        }
        if has("sensor") || has("climate") {
            push(format!("what is the temperature in {a}"));
        }
    }
    let mut stat = vec!["what time is it", "what is the date", "set a timer for 5 minutes"];
    if has_weather {
        stat.push("what is the weather like");
    }
    for t in stat {
        out.push(Sugg { text: t.into(), sub: "built-in".into(), icon: icon_for("").into(), pen: 0 });
    }
    out
}

fn match_score(q: &str, text: &str) -> Option<i64> {
    let t = text.to_lowercase();
    if t == q {
        return Some(120);
    }
    if t.starts_with(q) {
        return Some(100);
    }
    if t.contains(&format!(" {q}")) {
        return Some(70);
    }
    // every query token found in order
    let mut pos = 0;
    for tok in q.split_whitespace() {
        match t[pos..].find(tok) {
            Some(i) => pos += i + tok.len(),
            None => return None,
        }
    }
    Some(40)
}

fn hist_boost(h: &Hist) -> i64 {
    let recency = if now() - h.last < 86_400 { 10 } else { 0 };
    (h.count.min(20) as i64) * 4 + recency
}

fn recent(limit: usize) -> Vec<Sugg> {
    let h: History = load("history.json");
    let mut v: Vec<_> = h.cmds.into_iter().collect();
    v.sort_by(|a, b| b.1.last.cmp(&a.1.last));
    v.into_iter()
        .take(limit)
        .map(|(text, e)| Sugg { text, sub: format!("recent  ·  used {}×", e.count), icon: icon_for("history").into(), pen: 0 })
        .collect()
}

fn suggest(query: &str, cache: &Cache, with_history: bool) -> Vec<Sugg> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return if with_history { recent(MAX_SUGG) } else { vec![] };
    }
    let hist: History = load("history.json");
    let mut best: HashMap<String, (i64, Sugg)> = HashMap::new();
    let mut consider = |s: Sugg, extra: i64| {
        if let Some(base) = match_score(&q, &s.text) {
            let key = s.text.to_lowercase();
            let boost = hist.cmds.get(&s.text).map(hist_boost).unwrap_or(0);
            let score = base + boost + extra - s.pen - (s.text.len() as i64) / 20;
            match best.get(&key) {
                Some((old, _)) if *old >= score => {}
                _ => {
                    best.insert(key, (score, s));
                }
            }
        }
    };
    for s in candidates(cache) {
        consider(s, 0);
    }
    for (text, e) in hist.cmds.iter().filter(|_| with_history) {
        consider(
            Sugg { text: text.clone(), sub: format!("recent  ·  used {}×", e.count), icon: icon_for("history").into(), pen: 0 },
            -1,
        );
    }
    let mut v: Vec<_> = best.into_values().collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.text.cmp(&b.1.text)));
    v.into_iter().take(MAX_SUGG).map(|(_, s)| s).collect()
}

// ---------------------------------------------------------------- UI state

#[derive(Serialize, Deserialize, Default)]
struct UiState {
    sugg: Vec<Sugg>,
    sel: i64,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

fn rows(ui: &UiState) -> Value {
    Value::Array(
        ui.sugg
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let hi = i as i64 == ui.sel;
                json!({
                    "cmd": s.text,
                    "title.text": clip(&s.text, 64),
                    "sub.text": clip(&s.sub, 34),
                    "icon.image.src": s.icon,
                    "row.background": if hi { json!("alfredSelectedResultBackgroundColor") } else { Value::Null },
                    "title.colour": if hi { "alfredSelectedResultTextColor" } else { "labelColor" },
                    "sub.colour": if hi { "alfredSelectedResultSubtextColor" } else { "secondaryLabelColor" },
                })
            })
            .collect(),
    )
}

const ROW_HEIGHT: usize = 27;

/// Content for the "suggbox" container: the list only when there is something
/// to show, sized to its rows, so no empty gap sits above the transcript.
fn sugg_box(ui: &UiState) -> Value {
    if ui.sugg.is_empty() {
        return json!({ "components": [] });
    }
    let def = env::current_exe()
        .ok()
        .and_then(|e| e.ancestors().nth(2).map(|d| d.join("components/suggestions.json")))
        .and_then(|f| fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let Some(mut dv) = def else { return json!({ "components": [] }) };
    dv["constraints"] = json!({ "size": { "height": ui.sugg.len() * ROW_HEIGHT + 8 } });
    dv["data"] = json!({ "src": rows(ui) });
    json!({ "components": [dv] })
}

fn set_suggestions(query: &str) -> Value {
    let sugg = match cache() {
        Ok(c) => suggest(query, &c, false), // window: no recent/history entries
        Err(e) => vec![Sugg { text: String::new(), sub: e, icon: "exclamationmark.triangle".into(), pen: 0 }],
    };
    let ui = UiState { sugg, sel: -1 };
    save("ui.json", &ui);
    sugg_box(&ui)
}

// ---------------------------------------------------------------- conversation

#[derive(Serialize, Deserialize, Clone)]
struct Turn {
    user: bool,
    text: String,
    kind: String,
    ok: Vec<String>,
    failed: Vec<String>,
    ts: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct Convo {
    id: Option<String>,
    last: u64,
    turns: Vec<Turn>,
    pending: Option<String>,
}

fn convo() -> Convo {
    let mut c: Convo = load("convo.json");
    if c.pending.is_none() && c.last > 0 && now() - c.last > IDLE_RESET {
        c = Convo::default();
    }
    c
}

fn call_assist(text: &str, conv_id: Option<&str>) -> (Turn, Option<String>) {
    let mut turn = Turn { user: false, text: String::new(), kind: "error".into(), ok: vec![], failed: vec![], ts: now() };
    // "restart home assistant": Assist can't restart HA, so confirm and do it here
    if let Some(r) = restart::handle(text) {
        match r {
            Ok((done, msg)) => {
                turn.kind = if done { "action_done" } else { "query_answer" }.into();
                turn.text = msg;
            }
            Err(e) => turn.text = e,
        }
        return (turn, conv_id.map(str::to_string));
    }
    // "open … on my pc": Assist can't reach this Mac, so handle it here
    if let Some(r) = open::handle(text) {
        match r {
            Ok(msg) => {
                turn.kind = "action_done".into();
                turn.text = msg;
            }
            Err(e) => turn.text = e,
        }
        return (turn, conv_id.map(str::to_string));
    }
    let c = match cfg() {
        Ok(c) => c,
        Err(e) => {
            turn.text = e;
            return (turn, None);
        }
    };
    let mut body = json!({ "text": text });
    if let Some(id) = conv_id {
        body["conversation_id"] = json!(id);
    }
    if let Some(l) = &c.lang {
        body["language"] = json!(l);
    }
    if let Some(a) = &c.agent {
        body["agent_id"] = json!(a);
    }
    // Assist may call script.open_on_pc while answering; open those pages here
    let (res, opened) = open::watch_during(&c, || {
        agent(90)
            .post(&format!("{}/api/conversation/process", c.url))
            .set("Authorization", &format!("Bearer {}", c.token))
            .send_json(body)
    });
    let v: Value = match res.map_err(http_err).and_then(|r| r.into_json().map_err(|e| e.to_string())) {
        Ok(v) => v,
        Err(e) => {
            turn.text = e;
            return (turn, None);
        }
    };
    let r = &v["response"];
    turn.kind = r["response_type"].as_str().unwrap_or("query_answer").to_string();
    turn.text = r["speech"]["plain"]["speech"].as_str().unwrap_or("(no speech)").to_string();
    let names = |k: &str| -> Vec<String> {
        r["data"][k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str().map(str::to_string))
            .collect()
    };
    turn.ok = names("success");
    for o in opened {
        match o {
            Ok(l) => turn.ok.push(format!("opened {l} on this Mac")),
            Err(e) => turn.failed.push(e),
        }
    }
    turn.failed = names("failed");
    (turn, v["conversation_id"].as_str().map(str::to_string))
}

// ---------------------------------------------------------------- HTML transcript

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Tiny markdown subset: **bold**, `code`, "- " bullets, line breaks.
fn md(s: &str) -> String {
    fn inline(l: &str) -> String {
        let mut out = String::new();
        let (mut b, mut c) = (false, false);
        let mut rest = l;
        while !rest.is_empty() {
            if !c && rest.starts_with("**") {
                out.push_str(if b { "</b>" } else { "<b>" });
                b = !b;
                rest = &rest[2..];
            } else if rest.starts_with('`') {
                out.push_str(if c { "</code>" } else { "<code>" });
                c = !c;
                rest = &rest[1..];
            } else {
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
        if c {
            out.push_str("</code>");
        }
        if b {
            out.push_str("</b>");
        }
        out
    }
    let mut out = String::new();
    let mut in_list = false;
    for line in esc(s.trim()).lines() {
        let t = line.trim_start();
        if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            if !in_list {
                out.push_str("<ul>");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>", inline(item)));
        } else {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            if t.is_empty() {
                out.push_str("<div class=gap></div>");
            } else {
                out.push_str(&format!("<div>{}</div>", inline(line)));
            }
        }
    }
    if in_list {
        out.push_str("</ul>");
    }
    out
}

const CSS: &str = r#"
:root{--bg:#f6f6f7;--fg:#1d1d1f;--muted:#6e6e73;--user:#0a84ff;--userfg:#fff;--bot:#fff;--line:#e3e3e6;--ok:#248a3d;--okbg:#e5f6ea;--err:#c5221f;--errbg:#fde8e7;--code:#eef0f3}
@media (prefers-color-scheme:dark){:root{--bg:#1e1e20;--fg:#f2f2f5;--muted:#9a9aa1;--user:#0a84ff;--userfg:#fff;--bot:#2c2c2f;--line:#38383c;--ok:#5ad27a;--okbg:#1f3a27;--err:#ff6b63;--errbg:#43201f;--code:#3a3a3e}}
*{box-sizing:border-box}html,body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.45 -apple-system,BlinkMacSystemFont,sans-serif}
main{padding:14px 16px 18px;display:flex;flex-direction:column;gap:10px;min-height:100vh}
.row{display:flex}.row.u{justify-content:flex-end}
.b{max-width:82%;padding:8px 12px;border-radius:14px;background:var(--bot);border:1px solid var(--line);overflow-wrap:anywhere}
.u .b{background:var(--user);color:var(--userfg);border-color:transparent;border-bottom-right-radius:4px}
.a .b{border-bottom-left-radius:4px}
.a.error .b{background:var(--errbg);border-color:transparent;color:var(--err)}
.meta{font-size:11px;color:var(--muted);margin:2px 4px 0}
.chips{display:flex;flex-wrap:wrap;gap:4px;margin-top:6px}
.chip{font-size:11.5px;padding:1px 8px;border-radius:99px;background:var(--okbg);color:var(--ok)}
.chip.f{background:var(--errbg);color:var(--err)}
code{font:12.5px ui-monospace,Menlo,monospace;background:var(--code);padding:0 4px;border-radius:4px}
ul{margin:4px 0;padding-left:18px}.gap{height:6px}
.empty{margin:auto;text-align:center;color:var(--muted)}
.empty h2{font-weight:600;font-size:16px;color:var(--fg);margin:0 0 6px}
kbd{font:11px -apple-system;border:1px solid var(--line);border-radius:4px;padding:0 5px;background:var(--bot)}
.dots span{display:inline-block;width:6px;height:6px;margin:0 2px;border-radius:50%;background:var(--muted);animation:d 1s infinite ease-in-out}
.dots span:nth-child(2){animation-delay:.15s}.dots span:nth-child(3){animation-delay:.3s}
@keyframes d{0%,80%,100%{opacity:.25;transform:translateY(0)}40%{opacity:1;transform:translateY(-3px)}}
"#;

fn render(c: &Convo) -> Value {
    let mut body = String::new();
    if c.turns.is_empty() && c.pending.is_none() {
        body.push_str(
            "<div class=empty><h2>Ask Home Assistant</h2>\
             <div><kbd>↑</kbd> <kbd>↓</kbd> pick suggestion · <kbd>⇥</kbd> complete · <kbd>↩</kbd> send</div>\
             <div style='margin-top:4px'><kbd>⌘K</kbd> new conversation · <kbd>⌘R</kbd> reload entities</div></div>",
        );
    }
    for t in &c.turns {
        if t.user {
            body.push_str(&format!("<div class='row u'><div class=b>{}</div></div>", esc(&t.text)));
            continue;
        }
        let mut chips = String::new();
        if !t.ok.is_empty() || !t.failed.is_empty() {
            chips.push_str("<div class=chips>");
            for n in &t.ok {
                chips.push_str(&format!("<span class=chip>✓ {}</span>", esc(n)));
            }
            for n in &t.failed {
                chips.push_str(&format!("<span class='chip f'>✕ {}</span>", esc(n)));
            }
            chips.push_str("</div>");
        }
        let label = match t.kind.as_str() {
            "action_done" => "done",
            "query_answer" => "answer",
            "error" => "error",
            k => k,
        };
        body.push_str(&format!(
            "<div><div class='row a {}'><div class=b>{}{}</div></div><div class=meta>{}</div></div>",
            esc(&t.kind),
            md(&t.text),
            chips,
            label
        ));
    }
    if c.pending.is_some() {
        body.push_str("<div class='row a'><div class='b dots'><span></span><span></span><span></span></div></div>");
    }
    let html = format!(
        "<!doctype html><html><head><meta charset=utf-8><style>{CSS}</style></head>\
         <body><main>{body}</main><script>window.scrollTo(0,document.body.scrollHeight)</script></body></html>"
    );
    // New file per render so the webkitview always reloads.
    let dir = data_dir().join("chat");
    let _ = fs::create_dir_all(&dir);
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let _ = fs::remove_file(e.path());
        }
    }
    let path = dir.join(format!("chat-{}.html", now_ms()));
    let _ = fs::write(&path, html);
    json!({ "src": path.to_string_lossy() })
}

// ---------------------------------------------------------------- commands

fn update(ids: Value) -> Value {
    // Swapping the suggestion list in/out changes its container's size; Alfred
    // only recomputes the layout when asked (`relayout`), otherwise the list
    // stays in a 0-height container and never shows.
    let relayout = ids.get("suggbox").is_some();
    json!({ "update": { "relayout": relayout, "ids": ids } })
}

fn cmd_sf(query: &str) -> Value {
    let q = query.trim();
    if let Some(cmd) = q.strip_prefix(':') {
        return cmd_items(cmd, ":");
    }
    // `ha lights …`, `ha climate …`, `ha automations …`, `ha devices …`: entity browser
    if entities::is_browse_query(q) {
        return browse_items(query);
    }
    // Alfred bar: categories to browse + "ask Assist" for free text.
    // (Assist autocompletion lives in the Assist window, not here.)
    let mut items = Vec::new();
    let ql = q.to_lowercase();
    if q.is_empty() {
        items.push(json!({ "title": "Open Home Assistant Assist", "subtitle": "↩ open the chat window  ·  ⌥↩ open in browser  ·  or type a command",
            "arg": "", "autocomplete": "", "valid": true, "variables": { "action": "" },
            "mods": { "alt": { "valid": true, "arg": ha_url().unwrap_or_default(), "subtitle": "⌥↩ open Home Assistant in the browser" } }, }));
    } else {
        items.push(json!({ "title": format!("Ask Assist: {q}"), "subtitle": "↩ open the Assist window and send it",
            "arg": q, "autocomplete": q, "valid": true, "variables": { "action": "" },
            "mods": { "alt": { "valid": true, "arg": ha_url().unwrap_or_default(), "subtitle": "⌥↩ open Home Assistant in the browser" } }, }));
    }
    for (kw, title, sub, dom) in CATEGORIES {
        if ql.is_empty() || kw.starts_with(&ql) || title.to_lowercase().starts_with(&ql) {
            items.push(json!({ "title": title, "subtitle": sub, "valid": false, "autocomplete": format!("{kw} "),
                "uid": format!("category.{kw}"), "icon": { "path": entities::icon_path(dom, match *dom { "cover" => "open", "lock" => "locked", _ => "on" }) } }));
        }
    }
    json!({ "items": items })
}

/// (keyword, title, subtitle, icon domain) shown as selectable options in the Alfred bar.
const CATEGORIES: &[(&str, &str, &str, &str)] = &[
    ("lights", "Lights", "Toggle, brightness and color", "light"),
    ("switches", "Switches", "Toggle switches  ·  ha sw", "switch"),
    ("climate", "Climate", "Air conditioners and thermostats", "climate"),
    ("fans", "Fans", "Toggle fans", "fan"),
    ("covers", "Covers", "Blinds, shutters, garage doors", "cover"),
    ("locks", "Locks", "Lock / unlock", "lock"),
    ("auto", "Automations", "Run, enable/disable, edit, traces  ·  ha auto", "automation"),
    ("scripts", "Scripts", "Run scripts  ·  ⌥↩ edit", "script"),
    ("buttons", "Buttons", "Press buttons", "button"),
    ("todo", "To-do lists", "Shopping and to-do lists  ·  ↩ mark done, type to add", "todo"),
    ("devices", "Devices", "Find a device and its entities  ·  ha dev", "device"),
];

fn cmd_init(query: &str) -> Value {
    let q = query.trim();
    let mut c = convo();
    if !q.is_empty() {
        c.turns.push(Turn { user: true, text: q.into(), kind: "user".into(), ok: vec![], failed: vec![], ts: now() });
        c.pending = Some(q.into());
        c.last = now();
    }
    save("convo.json", &c);
    update(json!({
        "query": { "text": q, "focus": true },
        "suggbox": set_suggestions(q),
        "transcript": render(&c),
    }))
}

fn cmd_nav(dir: &str) -> Value {
    let mut ui: UiState = load("ui.json");
    let n = ui.sugg.len() as i64;
    if n == 0 {
        return json!({});
    }
    ui.sel = match dir {
        "up" => (ui.sel - 1).max(-1),
        _ => (ui.sel + 1).min(n - 1),
    };
    save("ui.json", &ui);
    update(json!({ "suggestions": { "data": { "src": rows(&ui) } } }))
}

fn fill(text: &str) -> Value {
    update(json!({
        "query": { "text": text, "focus": true },
        "suggbox": set_suggestions(text),
    }))
}

fn cmd_complete(query: &str) -> Value {
    let ui: UiState = load("ui.json");
    let pick = if ui.sel >= 0 {
        ui.sugg.get(ui.sel as usize)
    } else {
        ui.sugg.iter().find(|s| !s.text.eq_ignore_ascii_case(query.trim()))
    };
    match pick {
        Some(s) if !s.text.is_empty() => fill(&s.text),
        _ => json!({}),
    }
}

fn cmd_submit(query: &str) -> Value {
    let ui: UiState = load("ui.json");
    let text = match ui.sugg.get(ui.sel.max(0) as usize) {
        Some(s) if ui.sel >= 0 && !s.text.is_empty() => s.text.clone(),
        _ => query.trim().to_string(),
    };
    if text.is_empty() {
        return json!({});
    }
    let mut c = convo();
    if c.pending.is_some() {
        return json!({ "sound": { "src": "Basso" } });
    }
    c.turns.push(Turn { user: true, text: text.clone(), kind: "user".into(), ok: vec![], failed: vec![], ts: now() });
    c.pending = Some(text.clone());
    c.last = now();
    save("convo.json", &c);
    // keep the sent text in the field: edit it and press ↩ to send again
    update(json!({
        "query": { "text": text, "focus": true },
        "suggbox": set_suggestions(&text),
        "transcript": render(&c),
    }))
}

fn cmd_ask() -> Value {
    let c0 = convo();
    let Some(text) = c0.pending.clone() else { return json!({}) };
    let (turn, new_id) = call_assist(&text, c0.id.as_deref());
    // Re-read: other commands may have run meanwhile.
    let mut c: Convo = load("convo.json");
    if turn.kind != "error" {
        remember(&text);
    }
    if new_id.is_some() {
        c.id = new_id;
    }
    c.turns.push(turn);
    if c.turns.len() > MAX_TURNS {
        let cut = c.turns.len() - MAX_TURNS;
        c.turns.drain(..cut);
    }
    c.pending = None;
    c.last = now();
    save("convo.json", &c);
    update(json!({ "transcript": render(&c) }))
}

fn cmd_reset() -> Value {
    let c = Convo::default();
    save("convo.json", &c);
    update(json!({ "transcript": render(&c), "query": { "text": "", "focus": true } }))
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    // Invoked as `ha` (terminal symlink): CLI mode.
    let argv0 = env::args().next().unwrap_or_default();
    if std::path::Path::new(&argv0).file_name().map(|n| n == "ha").unwrap_or(false) {
        std::process::exit(cli::run(&args));
    }
    let a1 = args.get(1).map(String::as_str).unwrap_or("");
    let out = match args.first().map(String::as_str).unwrap_or("") {
        "sf" => cmd_sf(a1),
        "sfc" => cmd_items(a1.trim().trim_start_matches(':'), ""),
        "init" => cmd_init(a1),
        "suggest" => update(json!({ "suggbox": set_suggestions(a1) })),
        "nav" => cmd_nav(a1),
        "complete" => cmd_complete(a1),
        "pick" if !a1.trim().is_empty() => fill(a1),
        "pick" => json!({}),
        "submit" => cmd_submit(a1),
        "ask" => cmd_ask(),
        "reset" => cmd_reset(),
        "open" => {
            // from the Assist window: report failures as a notification
            match open_in_browser(a1) {
                Ok(_) => println!("{{}}"),
                Err(e) => println!("{}", json!({ "notification": { "post": [{ "uid": "ha-open", "title": "Home Assistant", "text": e }] } })),
            }
            return;
        }
        "list" => {
            println!("{}", browse_items(&args[1..].join(" ")));
            return;
        }
        "call" => {
            match entities::call(a1, args.get(2).map(String::as_str).unwrap_or("")) {
                Ok(()) => println!("{}", args.get(3).map(String::as_str).unwrap_or("Done")),
                Err(e) => println!("Error calling {a1}: {e}"),
            }
            return;
        }
        "action" => {
            println!("{}", cmd_action(a1, args.get(2).map(String::as_str).unwrap_or("")));
            return;
        }
        "refresh" => {
            let _ = fs::remove_file(data_dir().join("refresh.lock"));
            match refresh() {
                Ok(c) => {
                    let ui = UiState { sugg: vec![], sel: -1 };
                    save("ui.json", &ui);
                    json!({ "update": { "relayout": true, "ids": { "suggbox": sugg_box(&ui) } },
                            "notification": { "post": [{ "uid": "ha-refresh", "title": "Home Assistant",
                              "text": format!("Loaded {} entities, {} areas", c.entities.len(), c.areas.len()) }] } })
                }
                Err(e) => json!({ "notification": { "post": [{ "uid": "ha-refresh", "title": "Home Assistant", "text": e }] } }),
            }
        }
        other => json!({ "error": format!("unknown command: {other}") }),
    };
    println!("{out}");
}
