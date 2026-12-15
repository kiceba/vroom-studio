//! `vroom-studio install`: copies the program to `%LOCALAPPDATA%\vroom` and points the Roblox Studio
//! MCP server of Claude Code, Codex and Cursor at it. `vroom-studio uninstall` points them back at
//! Studio's own server. Each changed file is backed up first (`<file>.bak-vroom-studio`, once).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

const NAME: &str = "Roblox_Studio";

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn local() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default()
}

/// Where the program lives once installed.
fn installed() -> PathBuf {
    local().join("vroom").join("vroom-studio.exe")
}

/// Studio's own server, as Studio sets it up.
fn studio_own() -> (String, Vec<String>) {
    ("cmd.exe".into(), vec!["/c".into(), local().join("Roblox").join("mcp.bat").display().to_string()])
}

/// Whether an MCP server entry is Studio's server, or a proxy in front of it.
fn is_studio(name: &str, command: &str, args: &[String]) -> bool {
    let all = format!("{command} {}", args.join(" ")).to_lowercase();
    name == NAME || ["mcp.bat", "studiomcp", "studio-mcp", "vroom-studio"].iter().any(|s| all.contains(s))
}

/// A proxy's arguments name the server it starts; those are kept. Studio's own server needs none.
fn proxy_args(command: &str, args: &[String]) -> Vec<String> {
    let c = command.to_lowercase();
    if c.contains("studio-mcp") || c.contains("vroom-studio") { args.to_vec() } else { vec![] }
}

pub fn run(what: &str) -> Result<(), String> {
    let (command, label) = if what == "install" {
        let target = installed();
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        if me.canonicalize().ok() != target.canonicalize().ok() {
            std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
            if target.exists() {
                // A running copy cannot be overwritten, but it can be moved aside.
                let old = target.with_extension("old.exe");
                let _ = std::fs::remove_file(&old);
                std::fs::rename(&target, &old).map_err(|e| format!("moving the old copy aside: {e}"))?;
            }
            std::fs::copy(&me, &target).map_err(|e| format!("copying to {}: {e}", target.display()))?;
        }
        println!("Installed {}", target.display());
        (target.display().to_string(), "vroom-studio")
    } else {
        (studio_own().0, "Studio's own server")
    };
    let mut changed = 0;
    changed += json_config(&home().join(".claude.json"), "Claude Code", &command, what, true)?;
    changed += json_config(&home().join(".cursor").join("mcp.json"), "Cursor", &command, what, false)?;
    changed += codex_config(&home().join(".codex").join("config.toml"), &command, what)?;
    if changed == 0 {
        println!("No MCP client was found to set up.");
    } else {
        println!("Restart the MCP clients (or start new sessions) to use {label}.");
    }
    Ok(())
}

fn backup(path: &Path) -> Result<(), String> {
    let copy = PathBuf::from(format!("{}.bak-vroom-studio", path.display()));
    if !copy.exists() {
        std::fs::copy(path, &copy).map_err(|e| format!("backing up {}: {e}", path.display()))?;
    }
    Ok(())
}

fn new_args(what: &str, command: &str, args: &[String]) -> Vec<String> {
    if what == "install" { proxy_args(command, args) } else { studio_own().1 }
}

/// Claude Code (`~/.claude.json`: the user's servers and each project's) and Cursor (`mcp.json`).
/// `add`: when no entry is there, one is added for the user.
fn json_config(path: &Path, client: &str, command: &str, what: &str, projects: bool) -> Result<usize, String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(0) };
    let mut config: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut count = 0;
    let mut fix = |servers: &mut Value| {
        let Some(servers) = servers.as_object_mut() else { return };
        for (name, entry) in servers.iter_mut() {
            let old = entry["command"].as_str().unwrap_or_default().to_string();
            let args: Vec<String> = entry["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)).collect();
            if !is_studio(name, &old, &args) {
                continue;
            }
            entry["command"] = json!(command);
            entry["args"] = json!(new_args(what, &old, &args));
            count += 1;
        }
    };
    fix(&mut config["mcpServers"]);
    if projects && let Some(all) = config["projects"].as_object_mut() {
        for project in all.values_mut() {
            fix(&mut project["mcpServers"]);
        }
    }
    if count == 0 && what == "install" {
        if !config["mcpServers"].is_object() {
            config["mcpServers"] = json!({});
        }
        let mut entry = json!({"command": command, "args": []});
        if projects {
            entry = json!({"type": "stdio", "command": command, "args": [], "env": {}});
        }
        config["mcpServers"][NAME] = entry;
        count = 1;
    }
    if count > 0 {
        backup(path)?;
        let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        println!("{client}: {count} Roblox Studio server entr{} set ({})", if count == 1 { "y" } else { "ies" }, path.display());
    }
    Ok(count)
}

/// Codex (`~/.codex/config.toml`), edited in place so its comments and order stay.
fn codex_config(path: &Path, command: &str, what: &str) -> Result<usize, String> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(0) };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    let mut count = 0;
    if let Some(servers) = doc.get_mut("mcp_servers").and_then(|s| s.as_table_like_mut()) {
        for (name, entry) in servers.iter_mut() {
            let Some(entry) = entry.as_table_like_mut() else { continue };
            let old = entry.get("command").and_then(|c| c.as_str()).unwrap_or_default().to_string();
            let args: Vec<String> = entry
                .get("args")
                .and_then(|a| a.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if !is_studio(name.get(), &old, &args) {
                continue;
            }
            entry.insert("command", toml_edit::value(command));
            entry.insert("args", toml_edit::value(toml_edit::Array::from_iter(new_args(what, &old, &args))));
            count += 1;
        }
    }
    if count == 0 && what == "install" {
        let servers = doc.entry("mcp_servers").or_insert(toml_edit::table());
        if let Some(servers) = servers.as_table_mut() {
            servers.set_implicit(true);
            let mut entry = toml_edit::Table::new();
            entry.insert("command", toml_edit::value(command));
            entry.insert("args", toml_edit::value(toml_edit::Array::new()));
            servers.insert(NAME, toml_edit::Item::Table(entry));
            count = 1;
        }
    }
    if count > 0 {
        backup(path)?;
        std::fs::write(path, doc.to_string()).map_err(|e| format!("writing {}: {e}", path.display()))?;
        println!("Codex: {count} Roblox Studio server entr{} set ({})", if count == 1 { "y" } else { "ies" }, path.display());
    }
    Ok(count)
}
