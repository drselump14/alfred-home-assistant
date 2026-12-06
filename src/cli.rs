//! Terminal front-end, active when the binary is invoked as `ha`
//! (install.sh symlinks ~/.local/bin/ha -> the workflow's hass).
//!
//!   ha <text…>          ask Assist, print the answer (context kept for 10 min)
//!   ha                  interactive prompt (Ctrl-D to quit)
//!   ha -n <text…>       start a new conversation first
//!   ha token [-|--clipboard]   save the long-lived token to Keychain
//!   ha url <url>        set the Home Assistant URL
//!   ha agent [id|name]  list agents / choose one
//!   ha status           show URL, agent, token
//!   ha refresh          reload entities and areas
//!   ha open [path]      open Home Assistant in the browser
//!   ha listen           open what Assist asks for (script.open_on_pc); run by launchd
//!   ha call <domain.service> [json]   call a service directly (no Assist)
//!   ha completion zsh   print the zsh completion script

use crate::{agents, cache, call_assist, cmd_action, ha_agent, ha_url, load, remember, save, suggest, token, token_service};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};

const CLI_IDLE: u64 = 600;
const SUBCOMMANDS: &[&str] = &["token", "url", "agent", "status", "refresh", "open", "listen", "call", "completion", "help"];

#[derive(Serialize, Deserialize, Default)]
struct CliConvo {
    id: Option<String>,
    last: u64,
}

const HELP: &str = "ha — talk to Home Assistant Assist

  ha <text…>                 ask Assist (e.g. ha turn on kitchen light)
  ha                         interactive prompt, Ctrl-D to quit
  ha -n <text…>              start a new conversation first
  ha token [-|--clipboard]   save the long-lived token to Keychain (prompt, stdin, or clipboard)
  ha url <url>               set the Home Assistant URL
  ha agent [id|name]         list conversation agents / choose one
  ha status                  show URL, agent and token
  ha refresh                 reload entities and areas (used for completion)
  ha open [path|name]        open Home Assistant in the browser (ha open, ha open energy, ha open light.kitchen)
  ha listen --setup          create script.open_on_pc in HA and expose it to Assist
  ha listen                  open what Assist asks for via script.open_on_pc (runs as a LaunchAgent)
  ha call <domain.service> [json]   call a service directly, e.g. ha call script.foo '{\"x\":1}'
  ha completion zsh          print the zsh completion script

Settings are shared with the Alfred workflow (ha / ha:).";

pub fn run(args: &[String]) -> i32 {
    let first = args.first().map(String::as_str).unwrap_or("");
    match first {
        "" => repl(),
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            0
        }
        "token" => set_token_cli(args.get(1).map(String::as_str)),
        "url" => match args.get(1) {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => report(cmd_action("seturl", u)),
            _ => {
                eprintln!("usage: ha url https://homeassistant.local:8123");
                2
            }
        },
        "agent" => agent_cli(&args[1..].join(" ")),
        "status" => status(),
        "refresh" => report(cmd_action("refresh", "")),
        "listen" if args.get(1).map(String::as_str) == Some("--setup") => crate::open::setup(),
        "listen" => crate::open::listen(),
        "open" => match (args.len() > 1)
            .then(|| crate::cfg().and_then(|c| crate::open::open_target(&c, &args[1..].join(" "))))
            .unwrap_or_else(|| crate::open_in_browser("")) {
            Ok(what) => {
                println!("{what}");
                0
            }
            Err(e) => {
                eprintln!("ha: {e}");
                1
            }
        },
        "call" => match args.get(1) {
            Some(svc) => match crate::entities::call(svc, args.get(2).map(String::as_str).unwrap_or("")) {
                Ok(()) => {
                    if let Some(msg) = args.get(3) {
                        println!("{msg}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("ha: {svc}: {e}");
                    1
                }
            },
            None => {
                eprintln!("usage: ha call <domain.service> ['{{json}}'] [message]");
                2
            }
        },
        "completion" => {
            print!("{}", ZSH_COMPLETION);
            0
        }
        "__ws" => match crate::open::ws_once(&args[1..].join(" ")) {
            Ok(v) => {
                println!("{v}");
                0
            }
            Err(e) => {
                eprintln!("ha: {e}");
                1
            }
        },
        "__complete" => {
            complete(&args[1..].join(" "));
            0
        }
        "-n" | "--new" => {
            save("cli-convo.json", &CliConvo::default());
            if args.len() > 1 {
                ask(&args[1..].join(" "))
            } else {
                repl()
            }
        }
        _ => ask(&args.join(" ")),
    }
}

fn report(msg: String) -> i32 {
    if let Some(e) = msg.strip_prefix("⚠️ ") {
        eprintln!("ha: {e}");
        1
    } else {
        println!("{msg}");
        0
    }
}

fn ask(text: &str) -> i32 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    let mut conv: CliConvo = load("cli-convo.json");
    if crate::now() - conv.last > CLI_IDLE {
        conv.id = None;
    }
    let tty = io::stderr().is_terminal();
    if tty {
        eprint!("\x1b[2m…\x1b[0m");
        let _ = io::stderr().flush();
    }
    let (turn, new_id) = call_assist(text, conv.id.as_deref());
    if tty {
        eprint!("\r\x1b[K");
    }
    if turn.kind == "error" {
        eprintln!("ha: {}", turn.text);
        return 1;
    }
    remember(text);
    if new_id.is_some() {
        conv.id = new_id;
    }
    conv.last = crate::now();
    save("cli-convo.json", &conv);
    println!("{}", turn.text);
    let color = io::stdout().is_terminal();
    if !turn.ok.is_empty() {
        let s = format!("✓ {}", turn.ok.join(", "));
        println!("{}", if color { format!("\x1b[32m{s}\x1b[0m") } else { s });
    }
    if !turn.failed.is_empty() {
        let s = format!("✗ {}", turn.failed.join(", "));
        println!("{}", if color { format!("\x1b[31m{s}\x1b[0m") } else { s });
    }
    0
}

fn repl() -> i32 {
    if !io::stdin().is_terminal() {
        // piped input: one question per line
        let mut code = 0;
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            code |= ask(&line);
        }
        return code;
    }
    eprintln!("\x1b[2mHome Assistant Assist · {} · Ctrl-D to quit, /new for a new conversation\x1b[0m",
        ha_agent().unwrap_or_else(|| "default agent".into()));
    let stdin = io::stdin();
    loop {
        eprint!("\x1b[1;34mha›\x1b[0m ");
        let _ = io::stderr().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => {
                eprintln!();
                return 0;
            }
            Ok(_) => {}
        }
        match line.trim() {
            "" => continue,
            "/new" => {
                save("cli-convo.json", &CliConvo::default());
                eprintln!("\x1b[2mnew conversation\x1b[0m");
            }
            "/quit" | "/exit" | "exit" | "quit" => return 0,
            q => {
                ask(q);
            }
        }
    }
}

fn set_token_cli(mode: Option<&str>) -> i32 {
    let value = match mode {
        Some("--clipboard") => Command::new("/usr/bin/pbpaste").output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default(),
        Some("-") => {
            let mut s = String::new();
            let _ = io::stdin().read_line(&mut s);
            s
        }
        Some(v) => v.to_string(),
        None if !io::stdin().is_terminal() => {
            let mut s = String::new();
            let _ = io::stdin().read_line(&mut s);
            s
        }
        None => {
            // hidden prompt; no 128-char limit (unlike `security -w`)
            eprint!("Long-lived token (input hidden): ");
            let _ = io::stderr().flush();
            let _ = Command::new("/bin/stty").arg("-echo").stdin(Stdio::inherit()).status();
            let mut s = String::new();
            let _ = io::stdin().read_line(&mut s);
            let _ = Command::new("/bin/stty").arg("echo").stdin(Stdio::inherit()).status();
            eprintln!();
            s
        }
    };
    let code = report(cmd_action("settoken", value.trim()));
    if code == 0 && mode == Some("--clipboard") {
        let _ = Command::new("/bin/sh").args(["-c", "pbcopy </dev/null"]).status();
    }
    code
}

fn agent_cli(arg: &str) -> i32 {
    let list = match agents() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ha: {e}");
            return 1;
        }
    };
    let cur = ha_agent().unwrap_or_default();
    let arg = arg.trim().to_lowercase();
    if arg.is_empty() {
        for (id, name, control) in &list {
            println!(
                "{} {id:<36} {name}{}",
                if *id == cur { "✓" } else { " " },
                if *control { "" } else { "  (chat only — no device control)" }
            );
        }
        return 0;
    }
    match list.iter().find(|(id, name, _)| id.to_lowercase() == arg || name.to_lowercase() == arg) {
        Some((id, _, _)) => report(cmd_action("setagent", id)),
        None => {
            eprintln!("ha: no agent “{arg}” (run `ha agent` to list)");
            1
        }
    }
}

fn status() -> i32 {
    let tok = match token() {
        Ok(t) if t.len() > 4 => format!("…{} (Keychain “{}”)", &t[t.len() - 4..], token_service()),
        _ => "not set — run `ha token`".into(),
    };
    println!("url    {}", ha_url().unwrap_or_else(|| "not set — run `ha url <url>`".into()));
    println!("agent  {}", ha_agent().unwrap_or_else(|| "default".into()));
    println!("token  {tok}");
    0
}

/// zsh completion: print, one per line, the text that completes the current word.
/// `line` is everything after `ha` up to the cursor (current word included).
fn complete(line: &str) {
    let word_start = line.rfind(' ').map(|i| i + 1).unwrap_or(0);
    let lower = line.to_lowercase();
    if !line.contains(' ') {
        for s in SUBCOMMANDS.iter().filter(|s| s.starts_with(&lower)) {
            println!("{s}");
        }
    }
    if let Some(rest) = lower.strip_prefix("agent ") {
        if let Ok(list) = agents() {
            for (id, _, _) in list.iter().filter(|(id, _, _)| id.starts_with(rest.trim())) {
                println!("{id}");
            }
        }
        return;
    }
    if SUBCOMMANDS.iter().any(|s| lower.starts_with(&format!("{s} "))) {
        return;
    }
    let Ok(c) = cache() else { return };
    let mut seen = std::collections::HashSet::new();
    for s in suggest(line, &c, true) {
        if s.text.to_lowercase().starts_with(&lower) && s.text.len() > word_start {
            let rem = &s.text[word_start..];
            if seen.insert(rem.to_string()) {
                println!("{rem}");
            }
        }
    }
}

const ZSH_COMPLETION: &str = r#"#compdef ha
# zsh completion for `ha` (Home Assistant Assist). Install: ha completion zsh > ~/.zfunc/_ha
_ha() {
  local line="${(j: :)words[2,CURRENT]}"
  local -a cands
  cands=("${(@f)$(ha __complete "$line" 2>/dev/null)}")
  cands=(${cands:#})
  (( ${#cands} )) && compadd -U -- "${cands[@]}"
}
_ha "$@"
"#;
