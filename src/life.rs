//! Starting, restarting and quitting Studio, for agents. Closing goes through Studio's own close,
//! so unsaved changes bring up Studio's save prompt and the user decides; the tools wait for that.

use std::collections::HashSet;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::{Proxy, window};

pub const LAUNCH: &str = "launch_studio";
pub const RESTART: &str = "restart_studio";
pub const QUIT: &str = "quit_studio";

/// How long the user has to answer Studio's save prompt.
const PROMPT: Duration = Duration::from_secs(120);
/// How long a Studio has to start and open its place.
const STARTUP: Duration = Duration::from_secs(180);

/// What a place to open is.
enum Open {
    Nothing,
    Place { place: u64, universe: Option<u64> },
    File(String),
}

impl Open {
    fn read(arguments: &Value) -> Result<Open, String> {
        if let Some(file) = arguments["file_path"].as_str() {
            if !std::path::Path::new(file).exists() {
                return Err(format!("{file} does not exist"));
            }
            return Ok(Open::File(file.to_string()));
        }
        Ok(match arguments["place_id"].as_u64() {
            Some(place) => Open::Place { place, universe: arguments["universe_id"].as_u64() },
            None => Open::Nothing,
        })
    }

    fn arguments(&self) -> Vec<String> {
        match self {
            Open::Nothing => vec![],
            Open::Place { place, universe } => {
                let mut list = vec!["-task".into(), "EditPlace".into(), "-placeId".into(), place.to_string()];
                if let Some(universe) = universe {
                    list.extend(["-universeId".into(), universe.to_string()]);
                }
                list
            }
            Open::File(file) => vec!["-task".into(), "EditFile".into(), "-localPlaceFile".into(), file.clone()],
        }
    }

    fn wants_place(&self) -> bool {
        !matches!(self, Open::Nothing)
    }
}

impl Proxy {
    pub fn life(&self, name: &str, arguments: &Value) -> Result<String, String> {
        match name {
            LAUNCH => self.launch(Open::read(arguments)?),
            QUIT => {
                let studio = arguments["studio_id"].as_str().ok_or("studio_id is needed")?;
                self.quit(studio)?;
                Ok(format!("Studio {studio} has closed."))
            }
            RESTART => {
                let studio = arguments["studio_id"].as_str().ok_or("studio_id is needed")?;
                let entry = self.entry(studio)?;
                let open = match entry["placeId"].as_u64() {
                    Some(place) if place > 0 => Open::Place { place, universe: entry["universeId"].as_u64() },
                    // Studio gives only the file's name: its path is in the command line Studio was started with.
                    // Studio gives only the file's name; its window's title has the whole path.
                    _ if entry["file"].is_string() => match self.window_of(studio).ok().and_then(|(_, _, file)| file) {
                        Some(file) => Open::File(file),
                        None => Open::Nothing,
                    },
                    _ => Open::Nothing,
                };
                let unsaved = !open.wants_place() && entry["name"].is_string();
                self.quit(studio)?;
                let mut text = self.launch(open)?;
                if unsaved {
                    text.push_str(" The place had never been saved to Roblox or a file, so Studio opened on its start page: use list_place and open_place.");
                }
                Ok(text)
            }
            _ => Err(format!("unknown tool {name}")),
        }
    }

    fn studio_list(&self) -> Result<Vec<Value>, String> {
        let text = self.text("list_roblox_studios", json!({}))?;
        let list: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(list["studios"].as_array().cloned().unwrap_or_default())
    }

    fn entry(&self, studio: &str) -> Result<Value, String> {
        self.studio_list()?.into_iter().find(|s| s["id"] == studio).ok_or_else(|| format!("no Studio {studio}: list_roblox_studios lists them"))
    }

    /// The main window and process of a Studio, found by the place in its title, and the place
    /// file it has open: for a file the title is its whole path.
    fn window_of(&self, studio: &str) -> Result<(isize, u32, Option<String>), String> {
        let entry = self.entry(studio)?;
        let windows = window::studios();
        let place = entry["name"].as_str().map(|n| n.split(" (placeId").next().unwrap_or(n).to_string());
        let opened = |title: &str| title.strip_suffix(" - Roblox Studio").map(|t| t.trim_matches(['*', ' ']).to_string());
        let shows = |title: &str| match (&place, opened(title)) {
            (Some(place), Some(open)) => open == *place || std::path::Path::new(&open).file_name().is_some_and(|f| f == place.as_str()),
            (None, _) => title == "Roblox Studio",
            _ => false,
        };
        let file = |title: &str| opened(title).filter(|t| std::path::Path::new(t).is_file());
        let found: Vec<_> = windows.iter().filter(|(_, _, title)| shows(title)).collect();
        match found.as_slice() {
            [(window, process, title)] => Ok((*window, *process, file(title))),
            [] if windows.len() == 1 => Ok((windows[0].0, windows[0].1, file(&windows[0].2))),
            [] => Err("cannot find the window of that Studio".into()),
            _ => Err("several Studio windows show that place; close one by hand".into()),
        }
    }

    /// Closes a Studio as its close button does, and waits for it to end. A save prompt is the
    /// user's to answer; Cancel there keeps Studio open, and that is the answer.
    fn quit(&self, studio: &str) -> Result<(), String> {
        let (window, process, _) = self.window_of(studio)?;
        if let Some(popup) = window::popup(window) {
            return Err(format!("Studio shows \"{popup}\", and cannot close until it is answered. Ask the user to answer it."));
        }
        window::close(window);
        let start = Instant::now();
        let mut prompted = false;
        while window::running(process) {
            match window::popup(window) {
                Some(_) => prompted = true,
                None if prompted => {
                    // The prompt is gone and Studio is still there: the user chose Cancel.
                    std::thread::sleep(Duration::from_secs(2));
                    if window::running(process) {
                        return Err("The user cancelled closing Studio at its save prompt; it stays open.".into());
                    }
                }
                None if start.elapsed() > Duration::from_secs(15) => {
                    return Err("Studio did not close and shows no prompt. Try again, or ask the user.".into());
                }
                None => {}
            }
            if start.elapsed() > PROMPT {
                return Err(format!("Studio's save prompt has not been answered in {} s. Let the user answer it, then call again.", PROMPT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        self.places.lock().unwrap().remove(studio);
        Ok(())
    }

    /// Starts a Studio and waits until it is connected (and has its place open, if one was asked for).
    fn launch(&self, open: Open) -> Result<String, String> {
        let program = window::studio_program().ok_or("cannot find Roblox Studio: it is not installed for this user")?;
        let before: HashSet<String> = self.studio_list().unwrap_or_default().iter().filter_map(|s| s["id"].as_str().map(str::to_string)).collect();
        Command::new(&program).args(open.arguments()).spawn().map_err(|e| format!("starting Studio: {e}"))?;
        let start = Instant::now();
        while start.elapsed() < STARTUP {
            std::thread::sleep(Duration::from_secs(1));
            let Ok(list) = self.studio_list() else { continue };
            // Other Studios may get new ids too, so look for one that is new and ready.
            let ready = |s: &&Value| {
                s["id"].as_str().is_some_and(|id| !before.contains(id))
                    && (!open.wants_place() || s["mode"] == "Edit" && s["name"].is_string())
            };
            if let Some(new) = list.iter().find(ready) {
                let id = new["id"].as_str().unwrap_or_default();
                return Ok(format!("Studio started: studio_id {id}.\n{new}"));
            }
        }
        Err(format!("Studio did not connect within {} s. Is \"Enable Studio as MCP server\" on in Studio's settings?", STARTUP.as_secs()))
    }
}

pub fn add_tools(tools: &mut Vec<Value>) {
    let studio = json!({"type": "string", "description": "The Studio, as list_roblox_studios gives it."});
    tools.push(json!({
        "name": LAUNCH,
        "description": "Starts a new Roblox Studio, on its start page or straight into a place or a local place file, and returns once it is connected (and the place is open). Its studio_id is in the answer.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "place_id": {"type": "integer", "description": "A Roblox place to open (get ids from list_place)."},
                "universe_id": {"type": "integer", "description": "The experience of place_id. Optional."},
                "file_path": {"type": "string", "description": "The absolute path of a local .rbxl or .rbxlx file to open instead."},
            },
        },
        "annotations": {"title": "Launch Studio", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false},
    }));
    tools.push(json!({
        "name": RESTART,
        "description": "Closes a Studio and starts it again on the same place, for example after installing a plugin. Closing is like pressing Studio's close button: with unsaved changes Studio asks the user whether to save, and this waits up to 2 minutes for the answer. A place never saved to Roblox or a file comes back as the start page. The studio_id changes: the new one is in the answer.",
        "inputSchema": {"type": "object", "properties": {"studio_id": studio.clone()}, "required": ["studio_id"]},
        "annotations": {"title": "Restart Studio", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false},
    }));
    tools.push(json!({
        "name": QUIT,
        "description": "Closes a Studio, like pressing its close button: with unsaved changes Studio asks the user whether to save, and this waits up to 2 minutes for the answer.",
        "inputSchema": {"type": "object", "properties": {"studio_id": studio}, "required": ["studio_id"]},
        "annotations": {"title": "Quit Studio", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false},
    }));
}

