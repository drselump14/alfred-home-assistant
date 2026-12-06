//! Local "open … on my PC" intent. Assist runs on the Home Assistant server and
//! can't reach this Mac, so requests like "open the energy dashboard on my pc"
//! are caught here before they are sent, and opened in the default browser.
//!
//! Recognised: a verb (open / show / go to / pull up / bring up / display) plus
//! either a "here" marker (on my pc / mac / computer / laptop / here / in the
//! browser) or a target that is plainly a page ("… dashboard", "settings", …).
//! "open the garage door" has neither, so it still goes to Assist.

use crate::{cfg, load, now, save, Cfg};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::Command;
use std::time::Duration;

const VERBS: &[&str] = &["open up ", "open ", "show me ", "show ", "go to ", "pull up ", "bring up ", "display ", "launch "];
const MARKERS: &[&str] = &[
    "on my pc", "on this pc", "on the pc", "on my mac", "on this mac", "on the mac", "on my computer",
    "on this computer", "on my laptop", "on this laptop", "on my desktop", "on my screen", "on screen",
    "in the browser", "in my browser", "in browser", "on pc", "on mac", "here",
];
const FILLER: &[&str] = &["the", "my", "a", "please", "page", "for", "me", "up"];

/// (keywords, path, label). First keyword list hit wins; checked after exact dashboard titles.
const PAGES: &[(&[&str], &str, &str)] = &[
    (&["dashboard", "home", "overview", "home assistant", "default dashboard", "main dashboard"], "/", "Home Assistant"),
    (&["energy", "energy dashboard"], "/energy", "Energy"),
    (&["map"], "/map", "Map"),
    (&["logbook", "log book"], "/logbook", "Logbook"),
    (&["history"], "/history", "History"),
    (&["media", "media browser"], "/media-browser", "Media"),
    (&["todo", "to do", "to-do", "todo list", "to do list", "shopping list"], "/todo", "To-do lists"),
    (&["calendar"], "/calendar", "Calendar"),
    (&["settings", "config", "configuration"], "/config/dashboard", "Settings"),
    (&["automations", "automation"], "/config/automation/dashboard", "Automations"),
    (&["scripts"], "/config/script/dashboard", "Scripts"),
    (&["scenes"], "/config/scene/dashboard", "Scenes"),
    (&["devices"], "/config/devices/dashboard", "Devices"),
    (&["entities"], "/config/entities", "Entities"),
    (&["integrations"], "/config/integrations/dashboard", "Integrations"),
    (&["areas", "floors"], "/config/areas/dashboard", "Areas"),
    (&["helpers"], "/config/helpers", "Helpers"),
    (&["add-ons", "addons", "add ons", "apps"], "/hassio/dashboard", "Add-ons"),
    (&["logs", "system log", "error log"], "/config/logs", "Logs"),
    (&["developer tools", "dev tools", "states"], "/developer-tools/state", "Developer tools"),
    (&["template", "templates"], "/developer-tools/template", "Template editor"),
    (&["actions", "services"], "/developer-tools/action", "Actions"),
    (&["updates"], "/config/updates", "Updates"),
    (&["backups", "backup"], "/config/backup", "Backups"),
    (&["voice assistants", "assist", "voice"], "/config/voice-assistants", "Voice assistants"),
    (&["people", "users"], "/config/person", "People"),
    (&["zones"], "/config/zone", "Zones"),
    (&["system"], "/config/system", "System"),
    (&["profile"], "/profile", "Profile"),
];

#[derive(Serialize, Deserialize, Default)]
struct Dashboards {
    ts: u64,
    list: Vec<(String, String)>, // (title, url_path)
}

/// If `text` is an "open … here" request we can resolve locally, open it and
/// return the reply. Names we can't resolve go to Assist, which knows the
/// entities and calls `script.open_on_pc` (handled by `ha listen`).
pub fn handle(text: &str) -> Option<Result<String, String>> {
    let target = parse(text)?;
    let c = cfg().ok()?;
    let (path, label) = resolve(&c, &target).ok()?;
    Some(open_url(&c, &path).map(|_| format!("Opened {label} on this Mac.")))
}

/// Open `target` (entity_id, dashboard, page or name) — used by `ha listen` / `ha open`.
pub fn open_target(c: &Cfg, target: &str) -> Result<String, String> {
    let (path, label) = resolve(c, target)?;
    open_url(c, &path)?;
    Ok(label)
}

fn open_url(c: &Cfg, path: &str) -> Result<(), String> {
    let url = if path.starts_with("http") { path.to_string() } else { format!("{}{path}", c.url.trim_end_matches('/')) };
    if std::env::var_os("HASS_OPEN_DRY").is_some() {
        println!("[dry] {url}"); // testing: don't open a browser
        return Ok(());
    }
    Command::new("/usr/bin/open").arg(&url).status().map_err(|e| e.to_string())?;
    Ok(())
}

/// The page/dashboard/entity named in an "open … here" request, or None
/// when the text should go to Assist.
fn parse(text: &str) -> Option<String> {
    let mut t = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    for p in ["please ", "can you ", "could you ", "hey "] {
        if let Some(rest) = t.strip_prefix(p) {
            t = rest.to_string();
        }
    }
    let verb = VERBS.iter().find(|v| t.starts_with(**v))?;
    let mut target = t[verb.len()..].to_string();
    let mut here = false;
    for m in MARKERS {
        // bare "here" only with open ("show the temperature here" is a question)
        if *m == "here" && !verb.starts_with("open") {
            continue;
        }
        if let Some(i) = find_phrase(&target, m) {
            target.replace_range(i..i + m.len(), " ");
            here = true;
            break;
        }
    }
    let words: Vec<&str> = target.split_whitespace().filter(|w| !FILLER.contains(w)).collect();
    let target = words.join(" ");
    let is_page = target.ends_with("dashboard") || PAGES.iter().any(|(k, _, _)| k.contains(&target.as_str()));
    // e.g. "open the garage door": no marker, not a page → a device action for Assist
    (here || is_page).then_some(target)
}

/// Byte index of `phrase` in `s` on word boundaries.
fn find_phrase(s: &str, phrase: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find(phrase).map(|i| i + from) {
        let before = i == 0 || s.as_bytes()[i - 1] == b' ';
        let end = i + phrase.len();
        let after = end == s.len() || s.as_bytes()[end] == b' ';
        if before && after {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

fn resolve(c: &Cfg, target: &str) -> Result<(String, String), String> {
    let target = target.trim();
    // a path or full URL on this Home Assistant
    let base = c.url.trim_end_matches('/');
    if let Some(p) = target.strip_prefix(base).filter(|p| p.is_empty() || p.starts_with('/')).or_else(|| target.starts_with('/').then_some(target)) {
        let p = if p.is_empty() { "/" } else { p };
        let label = dashboards(c)
            .into_iter()
            .find(|(_, d)| p.trim_start_matches('/') == d)
            .map(|(t, _)| format!("the {t} dashboard"))
            .or_else(|| PAGES.iter().find(|(_, pp, _)| *pp == p).map(|(_, _, l)| l.to_string()))
            .unwrap_or_else(|| p.to_string());
        return Ok((p.to_string(), label));
    }
    // 0. an exact entity id from Assist, e.g. "light.kitchen" → its device page
    if is_entity_id(target) {
        return crate::entities::url_for_entity_id(c, target)
            .or_else(|| crate::entities::url_for_guessed_id(c, target))
            .ok_or_else(|| format!("no entity {target}"));
    }
    let lower = target.to_lowercase();
    let target = lower.as_str();
    let bare = target.trim_end_matches("dashboard").trim();
    let dash = dashboards(c);
    let norm = |s: &str| s.to_lowercase().replace(['-', '_'], " ");
    // 1. a dashboard by exact title or url path
    if let Some((title, path)) = dash.iter().find(|(t, p)| !bare.is_empty() && (norm(t) == bare || norm(p) == bare)) {
        return Ok((format!("/{path}"), format!("the {title} dashboard")));
    }
    // 2. a standard page
    if let Some((_, path, label)) = PAGES.iter().find(|(k, _, _)| k.contains(&target) || (!bare.is_empty() && k.contains(&bare))) {
        return Ok((path.to_string(), label.to_string()));
    }
    // 3. a dashboard whose title contains every word
    let words: Vec<&str> = bare.split_whitespace().collect();
    if !words.is_empty() {
        if let Some((title, path)) = dash.iter().find(|(t, _)| words.iter().all(|w| norm(t).contains(w))) {
            return Ok((format!("/{path}"), format!("the {title} dashboard")));
        }
    }
    // 4. an entity, automation or script by name
    if let Some((url, name)) = crate::entities::url_for_name(c, bare) {
        return Ok((url, name));
    }
    if target.is_empty() {
        return Ok(("/".into(), "Home Assistant".into()));
    }
    Err(format!("No dashboard, page or entity called “{target}”."))
}

fn is_entity_id(t: &str) -> bool {
    t.split_once('.').is_some_and(|(d, o)| {
        !d.is_empty() && !o.is_empty() && !t.contains(' ')
            && t.chars().all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '.')
    })
}

/// Dashboards from the websocket API (`lovelace/dashboards/list`), cached for a day.
fn dashboards(c: &Cfg) -> Vec<(String, String)> {
    let cached: Dashboards = load("dashboards.json");
    if !cached.list.is_empty() && now() - cached.ts < 86_400 {
        return cached.list;
    }
    match fetch_dashboards(c) {
        Ok(list) => {
            save("dashboards.json", &Dashboards { ts: now(), list: list.clone() });
            list
        }
        Err(_) => cached.list,
    }
}

type Ws = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// Authenticated websocket connection (IPv4 preferred, like the HTTP agent).
fn ws_connect(c: &Cfg, read_timeout: Option<Duration>) -> Result<Ws, String> {
    let base = c.url.trim_end_matches('/');
    let ws_url = format!("{}/api/websocket", base.replacen("https://", "wss://", 1).replacen("http://", "ws://", 1));
    let hostport = base.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    let default_port = if base.starts_with("https") { 443 } else { 80 };
    let addr = if hostport.contains(':') { hostport.to_string() } else { format!("{hostport}:{default_port}") };
    let mut addrs: Vec<_> = addr.to_socket_addrs().map_err(|e| e.to_string())?.collect();
    addrs.sort_by_key(|a| a.is_ipv6());
    let stream = addrs
        .iter()
        .find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(4)).ok())
        .ok_or("connect failed")?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let (mut ws, _) = tungstenite::client_tls(ws_url.as_str(), stream).map_err(|e| e.to_string())?;
    ws_recv(&mut ws)?; // auth_required
    ws_send(&mut ws, json!({ "type": "auth", "access_token": c.token }))?;
    if ws_recv(&mut ws)?["type"] != "auth_ok" {
        return Err("websocket auth failed (token?)".into());
    }
    if let tungstenite::stream::MaybeTlsStream::Rustls(t) = ws.get_ref() {
        let _ = t.get_ref().set_read_timeout(read_timeout);
    } else if let tungstenite::stream::MaybeTlsStream::Plain(t) = ws.get_ref() {
        let _ = t.set_read_timeout(read_timeout);
    }
    Ok(ws)
}

fn ws_send(ws: &mut Ws, v: Value) -> Result<(), String> {
    ws.send(v.to_string().into()).map_err(|e| e.to_string())
}

fn ws_recv(ws: &mut Ws) -> Result<Value, String> {
    loop {
        match ws.read().map_err(|e| e.to_string())? {
            tungstenite::Message::Text(t) => return serde_json::from_str(&t).map_err(|e| e.to_string()),
            tungstenite::Message::Close(_) => return Err("closed".into()),
            _ => {}
        }
    }
}

fn fetch_dashboards(c: &Cfg) -> Result<Vec<(String, String)>, String> {
    let mut ws = ws_connect(c, Some(Duration::from_secs(8)))?;
    ws_send(&mut ws, json!({ "id": 1, "type": "lovelace/dashboards/list" }))?;
    let res = ws_recv(&mut ws)?;
    let _ = ws.close(None);
    Ok(res["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d["title"].as_str()?.to_string(), d["url_path"].as_str()?.to_string())))
        .collect())
}

/// `ha __ws '<json>'`: send one websocket command (id added) and print the result. Debugging aid.
pub fn ws_once(msg: &str) -> Result<Value, String> {
    let c = cfg()?;
    let mut v: Value = serde_json::from_str(msg).map_err(|e| e.to_string())?;
    v["id"] = json!(1);
    let mut ws = ws_connect(&c, Some(Duration::from_secs(10)))?;
    ws_send(&mut ws, v)?;
    let r = ws_recv(&mut ws)?;
    let _ = ws.close(None);
    Ok(r)
}

pub const EVENT: &str = "alfred_ha_open";

/// `ha listen --setup`: create/update script.open_on_pc and expose it to Assist.
pub fn setup() -> i32 {
    let run = || -> Result<(), String> {
        let c = cfg()?;
        let mut body: Value = serde_json::from_str(include_str!("../ha/open_on_pc.json")).map_err(|e| e.to_string())?;
        // tell DeepSeek which pages exist: the tool description is what it reads
        let _ = std::fs::remove_file(crate::data_dir().join("dashboards.json"));
        let dash: Vec<String> = dashboards(&c).iter().map(|(t, p)| format!("{t} = /{p}")).collect();
        let pages: Vec<String> = PAGES.iter().filter(|(_, p, _)| *p != "/").map(|(_, p, l)| format!("{l} = {p}")).collect();
        let extra = format!(
            " The target may also be a path. Dashboards: {}. Pages: {}. Device pages are /config/devices/device/<device_id>; \
             any entity: pass its entity_id. Prefer an entity_id or one of these paths over guessing.",
            dash.join("; "), pages.join("; ")
        );
        if let Some(d) = body["description"].as_str() {
            body["description"] = json!(format!("{d}{extra}"));
        }
        crate::entities::post_json(&c, "/api/config/script/config/open_on_pc", body)?;
        std::thread::sleep(Duration::from_secs(1)); // let HA load the new script entity
        let mut ws = ws_connect(&c, Some(Duration::from_secs(8)))?;
        ws_send(&mut ws, json!({ "id": 1, "type": "homeassistant/expose_entity",
            "assistants": ["conversation"], "entity_ids": ["script.open_on_pc"], "should_expose": true }))?;
        let r = ws_recv(&mut ws)?;
        let _ = ws.close(None);
        if r["success"] != true {
            return Err(format!("expose failed: {}", r["error"]));
        }
        Ok(())
    };
    match run() {
        Ok(()) => {
            println!("script.open_on_pc created and exposed to Assist. Alfred and `ha` open its requests; run `ha listen` to also cover phone/voice.");
            0
        }
        Err(e) => {
            eprintln!("ha: {e}");
            1
        }
    }
}

/// Run `f` (the Assist request) while subscribed to `alfred_ha_open`, then open
/// whatever Assist asked for during it. Lets the Alfred window / `ha` open pages
/// without a background listener. Skipped when `ha listen` is running (it opens them).
pub fn watch_during<R>(c: &Cfg, f: impl FnOnce() -> R) -> (R, Vec<Result<String, String>>) {
    use std::sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc};
    if listener_running() {
        return (f(), vec![]);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<bool>();
    let (c2, stop2) = (c.clone(), stop.clone());
    let watcher = std::thread::spawn(move || -> Vec<String> {
        let mut got = vec![];
        let Ok(mut ws) = ws_connect(&c2, Some(Duration::from_millis(300))) else {
            let _ = ready_tx.send(false);
            return got;
        };
        if ws_send(&mut ws, json!({ "id": 1, "type": "subscribe_events", "event_type": EVENT })).is_err() {
            let _ = ready_tx.send(false);
            return got;
        }
        let mut ready = false;
        let mut idle_after_stop = 0;
        loop {
            match ws_recv(&mut ws) {
                Ok(v) if v["type"] == "result" && v["id"] == 1 && !ready => {
                    ready = true;
                    let _ = ready_tx.send(v["success"] == true);
                }
                Ok(v) if v["type"] == "event" => {
                    if let Some(t) = v["event"]["data"]["target"].as_str() {
                        got.push(t.to_string());
                    }
                }
                Ok(_) => {}
                Err(e) if e.contains("WouldBlock") || e.contains("timed out") || e.contains("Resource temporarily") => {
                    // after the reply arrives, give in-flight events ~0.6s
                    if stop2.load(Ordering::Relaxed) {
                        idle_after_stop += 1;
                        if idle_after_stop >= 2 {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !ready {
            let _ = ready_tx.send(false);
        }
        let _ = ws.close(None);
        got
    });
    let _ = ready_rx.recv_timeout(Duration::from_secs(4)); // don't block Assist on a slow socket
    let r = f();
    stop.store(true, Ordering::Relaxed);
    let targets = watcher.join().unwrap_or_default();
    let opened = targets
        .iter()
        .map(|t| open_target(c, t).map_err(|e| format!("couldn't open “{t}”: {e}")))
        .collect();
    (r, opened)
}

fn pid_file() -> std::path::PathBuf {
    crate::data_dir().join("listen.pid")
}

fn listener_running() -> bool {
    std::fs::read_to_string(pid_file())
        .ok()
        .and_then(|p| p.trim().parse::<i32>().ok())
        .is_some_and(|pid| Command::new("/bin/kill").args(["-0", &pid.to_string()]).status().is_ok_and(|s| s.success()))
}

/// `ha listen`: wait for `alfred_ha_open` events (fired by script.open_on_pc when
/// Assist is asked to open something on this computer) and open the target.
/// Reconnects forever; meant to run as a LaunchAgent.
pub fn listen() -> i32 {
    let _ = std::fs::write(pid_file(), std::process::id().to_string());
    let mut backoff = 2;
    loop {
        match cfg().and_then(|c| listen_once(&c)) {
            Ok(()) => backoff = 2,
            Err(e) => {
                eprintln!("[{}] listen: {e}; retrying in {backoff}s", now());
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(60);
            }
        }
    }
}

fn listen_once(c: &Cfg) -> Result<(), String> {
    // ping every 30s; a read timeout of 75s detects a dead connection
    let mut ws = ws_connect(c, Some(Duration::from_secs(30)))?;
    ws_send(&mut ws, json!({ "id": 1, "type": "subscribe_events", "event_type": EVENT }))?;
    eprintln!("[{}] listening for {EVENT} on {}", now(), c.url);
    let mut id = 1;
    let mut waiting_pong = false;
    loop {
        match ws_recv(&mut ws) {
            Ok(v) if v["type"] == "event" => {
                let target = v["event"]["data"]["target"].as_str().unwrap_or("").to_string();
                match open_target(c, &target) {
                    Ok(label) => eprintln!("[{}] opened {label} ({target})", now()),
                    Err(e) => eprintln!("[{}] open “{target}”: {e}", now()),
                }
            }
            Ok(v) if v["type"] == "pong" => waiting_pong = false,
            Ok(v) if v["type"] == "result" && v["success"] == false => return Err(format!("subscribe failed: {}", v["error"])),
            Ok(_) => {}
            Err(e) if e.contains("WouldBlock") || e.contains("timed out") || e.contains("Resource temporarily") => {
                if waiting_pong {
                    return Err("no pong; reconnecting".into());
                }
                id += 1;
                ws_send(&mut ws, json!({ "id": id, "type": "ping" }))?;
                waiting_pong = true;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn local() {
        for (q, t) in [
            ("open dashboard on my pc", "dashboard"),
            ("Open the energy dashboard", "energy dashboard"),
            ("show settings on my mac", "settings"),
            ("please open the logbook in the browser", "logbook"),
            ("open kitchen light here", "kitchen light"),
            ("can you show the office camera dashboard?", "office camera dashboard"),
            ("pull up history", "history"),
            ("open home assistant on my computer", "home assistant"),
        ] {
            assert_eq!(parse(q).as_deref(), Some(t), "{q}");
        }
    }

    #[test]
    fn assist() {
        for q in [
            "open the garage door",
            "open the living room blinds",
            "show the temperature here",
            "turn on the kitchen light",
            "what's the weather",
            "show me the weather",
            "open shutter",
        ] {
            assert_eq!(parse(q), None, "{q}");
        }
    }
}
