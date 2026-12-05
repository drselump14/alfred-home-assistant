# Home Assistant for Alfred

Control Home Assistant from [Alfred 6](https://www.alfredapp.com) by talking to **Assist** — with
autocompletion from your own entities and areas, and answers rendered in an Alfred UI chat window.
Works with any Home Assistant conversation agent, including LLM agents such as DeepSeek.
Also available as a terminal command, `ha`.

![icon](workflow/icon.png)

## Features

- **`ha`** — pick a category (Lights, Switches, Climate, Fans, Covers, Locks, Automations, Scripts, Buttons,
  To-do lists, Devices) to browse and control entities, or type a command and ↩ to ask Assist.
- **`ha lights|switches|climate|automations|devices …`** — entity browser: ↩ toggles, light menu
  (brightness, color), automation menu (run, enable/disable, edit, traces), device search, to-do lists (`ha todo`: ↩ mark done, type to add); ⌥↩ opens in browser.
- **Assist window** (Alfred 6 UI): autocompletion from your entities, areas and history, chat transcript, ↑/↓ pick a suggestion, ⇥ complete, ↩ send,
  edit + ↩ to resend, ⌘K new conversation, ⌘R reload entities. Follow-ups keep the conversation context.
- **`ha:` settings** — `ha:token` (stored in the macOS Keychain), `ha:url`, `ha:agent`
  (lists your agents and which can control devices), `ha:refresh`, `ha:status`.
- **External trigger `open`** — opens Alfred with `ha ` (bind it to a hotkey).
- **Terminal** — `ha turn on kitchen light`, interactive `ha`, `ha status|agent|url|token|refresh|call`,
  zsh completion.

## Install

Requires Alfred 6 with Powerpack, Rust (cargo), and `jq`.

```sh
./install.sh
```

This builds the `hass` binary, installs the workflow into your Alfred preferences folder,
links `~/.local/bin/ha` and writes zsh completion to `~/.zfunc/_ha`.

Then in Alfred: `ha:url https://homeassistant.local:8123`, copy a long-lived access token and
`ha:token` → *Save token from clipboard*, and optionally `ha:agent` to pick a conversation agent.
From a terminal: `ha url …`, `ha token`, `ha agent …`.

Other workflows and scripts can call services through the same settings:
`ha call script.my_script '{"key":"value"}' "Done"` (prints the message on success).

## Layout

- `src/main.rs` — Alfred script filter, Assist window backend, settings
- `src/cli.rs` — terminal front-end (active when invoked as `ha`)
- `src/entities.rs` — generic service call helper
- `workflow/` — `info.json` (becomes `info.plist`), `assist.alfredui/` (window UI), icon
- `tools/make-icon.swift` — draws the icon

---
Author: cakmet14. Originally based on
[vincentezw/alfred-homeassistant](https://github.com/vincentezw/alfred-homeassistant).
