//! "restart home assistant" from the Assist window.
//!
//! Assist agents can't restart Home Assistant themselves, so the request is
//! handled here: the first message asks for confirmation, a "yes" within
//! `CONFIRM_SECS` checks the configuration and then calls
//! `homeassistant.restart`.

use crate::{agent, cfg, load, now, save};
use serde_json::{json, Value};

const CONFIRM_SECS: u64 = 60;
const STATE: &str = "restart_confirm.json";

/// Some(reply) when `text` is a restart request or its confirmation,
/// None when it should go to Assist. Ok((done, text)): done = restart sent.
pub fn handle(text: &str) -> Option<Result<(bool, String), String>> {
    let t = normalize(text);
    if is_request(&t) {
        save(STATE, &now());
        return Some(Ok((
            false,
            format!("Restart Home Assistant? Send **yes** within {CONFIRM_SECS} s to confirm (anything else cancels)."),
        )));
    }
    let asked: u64 = load(STATE);
    if asked == 0 {
        return None;
    }
    save(STATE, &0u64);
    if now().saturating_sub(asked) > CONFIRM_SECS || !is_yes(&t) {
        return None; // expired or declined: treat as a normal message
    }
    Some(restart().map(|m| (true, m)))
}

fn normalize(text: &str) -> String {
    let mut t = text.trim().trim_end_matches(['.', '!', '?', '。', '！', '？']).to_lowercase();
    for p in ["please ", "can you ", "could you ", "hey ", "ok ", "okay "] {
        if let Some(rest) = t.strip_prefix(p) {
            t = rest.to_string();
        }
    }
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

const TARGETS: &[&str] = &["home assistant", "homeassistant", "ha", "hass", "home assistant server", "home assistant core", "the server", "server"];

fn is_request(t: &str) -> bool {
    // Japanese: "home assistantを再起動", "HAを再起動して"
    if t.contains("再起動") {
        return ["home assistant", "homeassistant", "ha", "hass", "ホームアシスタント"].iter().any(|k| t.contains(k));
    }
    let Some(rest) = ["restart ", "reboot "].iter().find_map(|v| t.strip_prefix(v)) else { return false };
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    let rest = rest.strip_suffix(" now").unwrap_or(rest);
    TARGETS.contains(&rest)
}

fn is_yes(t: &str) -> bool {
    matches!(t, "yes" | "y" | "yes restart" | "yes, restart" | "confirm" | "do it" | "restart" | "はい" | "うん")
}

fn restart() -> Result<String, String> {
    let c = cfg()?;
    let auth = format!("Bearer {}", c.token);
    // Refuse to restart into a broken config.
    let check: Value = agent(60)
        .post(&format!("{}/api/config/core/check_config", c.url))
        .set("Authorization", &auth)
        .send_json(json!({}))
        .map_err(crate::http_err)?
        .into_json()
        .map_err(|e| e.to_string())?;
    if check["result"].as_str() == Some("invalid") {
        let errs = check["errors"].as_str().unwrap_or("unknown error");
        return Err(format!("Configuration is invalid, not restarting:\n\n{errs}"));
    }
    match agent(20)
        .post(&format!("{}/api/services/homeassistant/restart", c.url))
        .set("Authorization", &auth)
        .send_json(json!({}))
    {
        Ok(_) => Ok("Restarting Home Assistant… it will be back in a minute.".into()),
        // HA often drops the connection or returns 502/504 while going down.
        Err(ureq::Error::Status(502 | 503 | 504, _)) | Err(ureq::Error::Transport(_)) => {
            Ok("Restart sent; Home Assistant is going down and will be back in a minute.".into())
        }
        Err(e) => Err(crate::http_err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests() {
        for s in ["restart home assistant", "Please restart Home Assistant.", "reboot ha", "restart the server now", "HAを再起動して"] {
            assert!(is_request(&normalize(s)), "{s}");
        }
        for s in ["restart the tv", "restart kitchen speaker", "is home assistant running", "restart"] {
            assert!(!is_request(&normalize(s)), "{s}");
        }
    }

    #[test]
    fn yes() {
        assert!(is_yes(&normalize("Yes!")));
        assert!(!is_yes(&normalize("no")));
    }
}
