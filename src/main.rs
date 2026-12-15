//! Stands between an MCP client and Roblox Studio's MCP server, and makes screen captures quick and
//! reliable. Studio answers only the last of several captures asked for at once; the others wait
//! until they time out after five minutes. Here they take turns, and while a place is edited the
//! picture comes straight from the viewport's window.
//!
//! It also keeps the connection alive. When Studio's server stops (Studio updated, closed, crashed),
//! a new one is started and the calls in flight are sent again. When Studio is opened again its
//! `studio_id` changes; a call with the old one goes to the Studio that has the same place open.
//!
//! And it lets agents start, restart and quit Studio (`launch_studio`, `restart_studio`,
//! `quit_studio`); closing leaves the save prompt to the user.
//!
//! The server to start is the command line, or the one that Studio installs.

mod install;
mod life;
mod window;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};

const OWN: &str = "vroom-studio:";
const MANY: &str = "screen_captures";
const VIEWS: usize = 24;
const SILENT: &str = "Studio did not answer";
/// What Studio's server says to a call for a Studio that has gone.
const GONE: &str = "is not connected";
/// What it says to a call for the place being edited while a playtest runs.
const PLAYING: &str = "Edit datamodel is not available in Play mode";
/// Seconds Studio has for one call, a little longer than clients wait themselves.
const ANSWERED: u64 = 330;

struct Proxy {
    /// How to start Studio's server: a program and its arguments, or none for the one Studio installs.
    launch: Vec<String>,
    server: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    /// The client's `initialize`, sent again to a new server.
    hello: Mutex<Option<Value>>,
    /// Requests sent to the server and not answered yet, in order, by id.
    pending: Mutex<Vec<(String, Value)>>,
    /// The place each Studio had open, by `studio_id`: its place id, or its name when unpublished.
    studios: Mutex<HashMap<String, String>>,
    /// Closed Studios and the ones that took over their place.
    aliases: Mutex<HashMap<String, String>>,
    /// Tools that only read, by the server's list: only these are sent again to a new server.
    readonly: Mutex<HashSet<String>>,
    /// Studios in a playtest that an agent started (with `start_stop_play`), not the user.
    agent_plays: Mutex<HashSet<String>>,
    /// The last lines of Studio's output already given to the client, by Studio.
    console: Mutex<HashMap<String, Vec<String>>>,
    client: Mutex<std::io::Stdout>,
    waiting: Mutex<HashMap<String, mpsc::Sender<Value>>>,
    /// Requests of the client for the list of tools, which gets one more.
    lists: Mutex<Vec<Value>>,
    /// Names of places, by Studio.
    places: Mutex<HashMap<String, String>>,
    /// The `_meta` the client sends with its calls. Newer Studio servers refuse calls without the protocol
    /// version and client capabilities in it, so the proxy's own calls carry the client's.
    meta: Mutex<Value>,
    next: AtomicU64,
}

type Answer = Result<Vec<Value>, String>;

#[derive(Clone)]
struct View {
    label: String,
    camera: Option<([f64; 3], [f64; 3])>,
}

fn point(v: &Value) -> Option<[f64; 3]> {
    let list = v.as_array()?;
    let [x, y, z] = list.as_slice() else { return None };
    Some([x.as_f64()?, y.as_f64()?, z.as_f64()?])
}

impl View {
    fn read(v: &Value, label: &str) -> Result<View, String> {
        let part = |name: &str| match &v[name] {
            Value::Null => Ok(None),
            p => point(p).map(Some).ok_or(format!("{name} must be three numbers")),
        };
        let camera = match (part("camera_position")?, part("look_at_position")?) {
            (Some(from), Some(to)) => Some((from, to)),
            (None, None) => None,
            _ => return Err("camera_position and look_at_position go together".into()),
        };
        Ok(View { label: label.to_string(), camera })
    }
}

impl Proxy {
    fn to_server(&self, message: &Value) {
        if let Some(server) = self.server.lock().unwrap().as_mut() {
            let _ = writeln!(server, "{message}").and_then(|_| server.flush());
        }
    }

    /// Sends a request, kept until answered so that a new server gets it too.
    fn ask(&self, message: &Value) {
        if !message["id"].is_null() && message["method"].is_string() {
            self.pending.lock().unwrap().push((message["id"].to_string(), message.clone()));
        }
        self.to_server(message);
    }

    /// Drops a request of the proxy's that will not be answered any more.
    fn forget(&self, id: &str) {
        let key = json!(id).to_string();
        self.pending.lock().unwrap().retain(|(k, _)| *k != key);
    }

    fn to_client(&self, message: &Value) {
        let mut out = self.client.lock().unwrap();
        let _ = writeln!(out, "{message}").and_then(|_| out.flush());
    }

    fn call(&self, tool: &str, arguments: Value, limit: Duration) -> Result<Value, String> {
        let id = format!("{OWN}{}", self.next.fetch_add(1, Ordering::Relaxed));
        let (send, receive) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id.clone(), send);
        let mut params = json!({"name": tool, "arguments": arguments});
        let meta = self.meta.lock().unwrap().clone();
        if !meta.is_null() {
            params["_meta"] = meta;
        }
        self.ask(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params}));
        let answer = receive.recv_timeout(limit);
        self.waiting.lock().unwrap().remove(&id);
        self.forget(&id);
        let answer = answer.map_err(|_| format!("{SILENT} {tool} in {} s", limit.as_secs()))?;
        if let Some(error) = answer.get("error") {
            return Err(error["message"].as_str().unwrap_or("error").to_string());
        }
        let result = answer["result"].clone();
        if result["isError"] == json!(true) {
            return Err(result["content"][0]["text"].as_str().unwrap_or("error").to_string());
        }
        Ok(result)
    }

    fn text(&self, tool: &str, arguments: Value) -> Result<String, String> {
        let result = self.call(tool, arguments, Duration::from_secs(10))?;
        Ok(result["content"][0]["text"].as_str().unwrap_or_default().to_string())
    }

    fn luau(&self, studio: &str, code: &str) -> Result<String, String> {
        self.text("execute_luau", json!({"studio_id": studio, "datamodel_type": "Edit", "code": code}))
    }

    /// The name of the place that is open, as the title of its window has it.
    fn place(&self, studio: &str) -> Result<String, String> {
        if let Some(name) = self.places.lock().unwrap().get(studio) {
            return Ok(name.clone());
        }
        let list: Value = serde_json::from_str(&self.text("list_roblox_studios", json!({}))?).map_err(|e| e.to_string())?;
        let entry = list["studios"].as_array().and_then(|l| l.iter().find(|s| s["id"] == studio)).ok_or("no such Studio")?;
        let name = match entry["name"].as_str() {
            Some(name) => name.split(" (placeId").next().unwrap_or(name).to_string(),
            // Some are listed without one.
            None => self.luau(studio, "return game:GetService(\"MarketplaceService\"):GetProductInfo(game.PlaceId).Name")?,
        };
        self.places.lock().unwrap().insert(studio.to_string(), name.clone());
        Ok(name)
    }

    /// The pictures from the window, or why there are none.
    fn from_window(&self, studio: &str, views: &[View]) -> Answer {
        let state = self.text("get_studio_state", json!({"studio_id": studio}))?;
        if !state.contains("Mode: Edit") {
            return Err("not editing".into());
        }
        let place = self.place(studio)?;
        let before = self.luau(
            studio,
            "local c = workspace.CurrentCamera return table.concat({c.ViewportSize.X, c.ViewportSize.Y, \
             c.Focus.X, c.Focus.Y, c.Focus.Z, c.CFrame:GetComponents()}, \",\")",
        )?;
        let numbers: Vec<&str> = before.split(',').collect();
        if numbers.len() != 17 {
            return Err(format!("no camera: {before}"));
        }
        let pixels = |k: usize| numbers[k].parse::<f64>().unwrap_or(0.0) as usize;
        let viewport = window::viewport(&place, (pixels(0), pixels(1))).ok_or_else(|| {
            self.places.lock().unwrap().remove(studio);
            "no window"
        })?;
        let mut pictures = Vec::new();
        let mut moved = false;
        let mut take = || -> Result<(), String> {
            for view in views {
                if let Some((from, to)) = view.camera {
                    moved = true;
                    self.luau(studio, &look(from, to))?;
                }
                pictures.push(settled(viewport).ok_or("no picture")?);
            }
            Ok(())
        };
        let taken = take();
        if moved {
            let (focus, frame) = (numbers[2..5].join(","), numbers[5..].join(","));
            self.luau(
                studio,
                &format!("local c = workspace.CurrentCamera c.CFrame = CFrame.new({frame}) c.Focus = CFrame.new({focus})"),
            )?;
        }
        taken?;
        let jpegs: Vec<Option<Vec<u8>>> = std::thread::scope(|s| {
            let parts: Vec<_> = pictures.iter().map(|p| s.spawn(|| p.jpeg())).collect();
            parts.into_iter().map(|p| p.join().ok().flatten()).collect()
        });
        let mut content = Vec::new();
        for (view, jpeg) in views.iter().zip(jpegs) {
            label(&mut content, views, view);
            let data = base64::engine::general_purpose::STANDARD.encode(jpeg.ok_or("no JPEG")?);
            content.push(json!({"type": "image", "data": data, "mimeType": "image/jpeg"}));
        }
        Ok(content)
    }

    /// The pictures from Studio's own tool, one after the other.
    fn from_studio(&self, studio: &str, views: &[View]) -> Answer {
        let mut content = Vec::new();
        for (k, view) in views.iter().enumerate() {
            let mut arguments = json!({"studio_id": studio, "capture_id": format!("{}_{k}", view.label)});
            if let Some((from, to)) = view.camera {
                arguments["camera_position"] = json!(from);
                arguments["look_at_position"] = json!(to);
            }
            // Another client that does not take turns may have taken this one's answer.
            let limit = Duration::from_secs(20);
            let mut result = self.call("screen_capture", arguments.clone(), limit);
            if result.as_ref().is_err_and(|e| e.starts_with(SILENT)) {
                result = self.call("screen_capture", arguments, limit);
            }
            let result = result.map_err(|e| if e.starts_with(SILENT) { format!("{e}. Is it minimised, busy or showing a dialog?") } else { e })?;
            label(&mut content, views, view);
            content.extend(result["content"].as_array().cloned().unwrap_or_default());
        }
        Ok(content)
    }

    fn capture(&self, name: &str, arguments: &Value) -> Answer {
        let studio = arguments["studio_id"].as_str().ok_or("studio_id is missing")?;
        match self.capture_in(studio, name, arguments) {
            Err(e) if e.contains(GONE) => match self.moved(studio) {
                Some(now) => {
                    let mut content = self.capture_in(&now, name, arguments)?;
                    content.push(json!({"type": "text", "text": moved_note(studio, &now)}));
                    Ok(content)
                }
                None => Err(e),
            },
            other => other,
        }
    }

    fn capture_in(&self, studio: &str, name: &str, arguments: &Value) -> Answer {
        let views = if name == MANY {
            let list = arguments["views"].as_array().ok_or("views is missing")?;
            if list.is_empty() || list.len() > VIEWS {
                return Err(format!("views must be 1 to {VIEWS}"));
            }
            let label = |k: usize, v: &Value| v["label"].as_str().map_or(format!("view {}", k + 1), str::to_string);
            list.iter().enumerate().map(|(k, v)| View::read(v, &label(k, v))).collect::<Result<Vec<_>, _>>()?
        } else {
            vec![View::read(arguments, arguments["capture_id"].as_str().unwrap_or("capture"))?]
        };
        let _turn = window::Turn::wait(studio, Duration::from_secs(120)).ok_or("other captures take too long")?;
        if arguments["clean"] == json!(true) {
            return self.from_studio(studio, &views);
        }
        self.from_window(studio, &views).or_else(|_| self.from_studio(studio, &views))
    }

    /// Keeps the client's `_meta`, or builds one from its `initialize` until a call brings its own.
    fn remember_meta(&self, message: &Value) {
        let params = &message["params"];
        let mut meta = self.meta.lock().unwrap();
        if params["_meta"].is_object() {
            *meta = params["_meta"].clone();
        } else if message["method"] == "initialize" && meta.is_null() {
            *meta = json!({
                "io.modelcontextprotocol/protocolVersion": params["protocolVersion"],
                "io.modelcontextprotocol/clientCapabilities": params["capabilities"],
            });
        }
    }

    /// A message of the client. Captures are answered here.
    fn client_says(self: &Arc<Self>, message: Value) {
        let name = message["params"]["name"].as_str().unwrap_or_default().to_string();
        self.remember_meta(&message);
        match message["method"].as_str() {
            Some("initialize") => *self.hello.lock().unwrap() = Some(message.clone()),
            Some("tools/list") => self.lists.lock().unwrap().push(message["id"].clone()),
            Some("tools/call") if name == "screen_capture" || name == MANY => {
                let proxy = self.clone();
                std::thread::spawn(move || {
                    let result = match proxy.capture(&name, &message["params"]["arguments"]) {
                        Ok(content) => json!({"content": content, "isError": false}),
                        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
                    };
                    proxy.to_client(&json!({"jsonrpc": "2.0", "id": message["id"], "result": result}));
                });
                return;
            }
            Some("tools/call") if [life::LAUNCH, life::RESTART, life::QUIT].contains(&name.as_str()) => {
                let proxy = self.clone();
                std::thread::spawn(move || {
                    let result = match proxy.life(&name, &message["params"]["arguments"]) {
                        Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
                        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
                    };
                    proxy.to_client(&json!({"jsonrpc": "2.0", "id": message["id"], "result": result}));
                });
                return;
            }
            Some("tools/call") if message["params"]["arguments"]["studio_id"].is_string() => {
                let proxy = self.clone();
                std::thread::spawn(move || proxy.studio_call(message));
                return;
            }
            _ => {}
        }
        self.ask(&message);
    }

    /// A call to one Studio. When that Studio is gone but another has the same place open, the call
    /// goes there, and the answer says so.
    fn studio_call(&self, mut message: Value) {
        let everything = message["params"]["arguments"]["all"] == json!(true);
        if let Some(arguments) = message["params"]["arguments"].as_object_mut() {
            arguments.remove("all");
        }
        let old = message["params"]["arguments"]["studio_id"].as_str().unwrap_or_default().to_string();
        let mut now = self.aliases.lock().unwrap().get(&old).cloned();
        let mut answer = self.forward(&message, now.as_deref().unwrap_or(&old));
        if gone(&answer)
            && let Some(other) = self.moved(&old)
        {
            answer = self.forward(&message, &other);
            now = Some(other);
        }
        if let Some(now) = now.clone().filter(|_| !gone(&answer))
            && let Some(content) = answer["result"]["content"].as_array_mut()
        {
            content.push(json!({"type": "text", "text": moved_note(&old, &now)}));
        }
        let studio = now.unwrap_or(old);
        if has_text(&answer, PLAYING) {
            answer = self.while_playing(&message, &studio);
        }
        if message["params"]["name"] == "start_stop_play" && answer["result"]["isError"] != json!(true) {
            let mut plays = self.agent_plays.lock().unwrap();
            if message["params"]["arguments"]["is_start"] == json!(true) {
                plays.insert(studio.clone());
            } else {
                plays.remove(&studio);
            }
        }
        if message["params"]["name"] == "get_console_output"
            && answer["result"]["isError"] != json!(true)
            && let Some(text) = answer["result"]["content"][0]["text"].as_str()
        {
            let text = self.new_output(&studio, text, everything);
            answer["result"]["content"][0]["text"] = json!(text);
        }
        answer["id"] = message["id"].clone();
        self.to_client(&answer);
    }

    /// Studio's output without the lines already given to the client, and with runs of the same line
    /// written once with a count. Studio sends the last 20 KB of it on every call.
    fn new_output(&self, studio: &str, text: &str, everything: bool) -> String {
        const TAIL: usize = 20;
        let lines: Vec<&str> = text.lines().collect();
        let mut console = self.console.lock().unwrap();
        let seen = console.get(studio).cloned().unwrap_or_default();
        let mut start = 0;
        if !everything && !seen.is_empty() {
            // Where the lines seen last time end, searching from the end.
            if let Some(end) = (seen.len()..=lines.len()).rev().find(|&end| lines[end - seen.len()..end] == seen[..]) {
                start = end;
            }
        }
        console.insert(studio.to_string(), lines[lines.len().saturating_sub(TAIL)..].iter().map(|l| l.to_string()).collect());
        drop(console);
        let mut out = String::new();
        if start > 0 {
            out.push_str(&format!("[{start} earlier lines were given before; all: true gives them again]\n"));
        }
        let fresh = &lines[start..];
        if fresh.is_empty() {
            out.push_str("[no new output]");
        }
        let mut k = 0;
        while k < fresh.len() {
            let run = fresh[k..].iter().take_while(|l| **l == fresh[k]).count();
            out.push_str(fresh[k]);
            if run > 1 {
                out.push_str(&format!("  (x{run})"));
            }
            out.push('\n');
            k += run;
        }
        out
    }

    /// A call for the place being edited, made while a playtest runs. Reading goes to the running
    /// server instead. A change stops the playtest when an agent started it; one the user started
    /// is left alone, and the answer says what to do.
    fn while_playing(&self, message: &Value, studio: &str) -> Value {
        let name = message["params"]["name"].as_str().unwrap_or_default();
        let readonly = self.readonly.lock().unwrap().contains(name);
        let note = |mut answer: Value, text: String| {
            if let Some(content) = answer["result"]["content"].as_array_mut() {
                content.push(json!({"type": "text", "text": text}));
            }
            answer
        };
        if readonly {
            let mut server = message.clone();
            server["params"]["arguments"]["datamodel_type"] = json!("Server");
            let answer = self.forward(&server, studio);
            return note(answer, "Studio is in a playtest, so this was read from the running server. It may differ from the place being edited.".into());
        }
        if self.agent_plays.lock().unwrap().contains(studio) {
            let stopped = self.call("start_stop_play", json!({"studio_id": studio, "is_start": false}), Duration::from_secs(60));
            let start = Instant::now();
            while stopped.is_ok() && start.elapsed() < Duration::from_secs(15) {
                if self.text("get_studio_state", json!({"studio_id": studio})).is_ok_and(|s| s.contains("Mode: Edit")) {
                    self.agent_plays.lock().unwrap().remove(studio);
                    let answer = self.forward(message, studio);
                    return note(answer, "The playtest an agent had started was stopped first, to make this change.".into());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        let text = "Studio is in a playtest that the user started, so the place cannot be changed now. Ask the user to stop it, or use datamodel_type Server or Client to work in the running game.";
        json!({"jsonrpc": "2.0", "result": {"content": [{"type": "text", "text": text}], "isError": true}})
    }

    /// Sends the client's call to a Studio under an id of the proxy, and waits for the whole answer.
    fn forward(&self, message: &Value, studio: &str) -> Value {
        let id = format!("{OWN}{}", self.next.fetch_add(1, Ordering::Relaxed));
        let (send, receive) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id.clone(), send);
        let mut own = message.clone();
        own["id"] = json!(id);
        own["params"]["arguments"]["studio_id"] = json!(studio);
        self.ask(&own);
        let answer = receive.recv_timeout(Duration::from_secs(ANSWERED));
        self.waiting.lock().unwrap().remove(&id);
        self.forget(&id);
        answer.unwrap_or_else(|_| {
            let text = format!("{SILENT} {} in {ANSWERED} s", message["params"]["name"].as_str().unwrap_or("call"));
            json!({"jsonrpc": "2.0", "result": {"content": [{"type": "text", "text": text}], "isError": true}})
        })
    }

    /// Notes the place of each Studio in a `list_roblox_studios` answer.
    fn remember_studios(&self, text: &str) {
        let Ok(list) = serde_json::from_str::<Value>(text) else { return };
        let mut studios = self.studios.lock().unwrap();
        for studio in list["studios"].as_array().into_iter().flatten() {
            let (Some(id), Some(place)) = (studio["id"].as_str(), place_key(studio)) else { continue };
            studios.insert(id.to_string(), place);
        }
    }

    /// The Studio that now has open the place a closed Studio had, when there is exactly one.
    fn moved(&self, old: &str) -> Option<String> {
        let text = self.text("list_roblox_studios", json!({})).ok()?;
        let place = self.studios.lock().unwrap().get(old).cloned();
        self.remember_studios(&text);
        let place = place?;
        let list: Value = serde_json::from_str(&text).ok()?;
        let same: Vec<&str> = list["studios"]
            .as_array()?
            .iter()
            .filter(|s| place_key(s).as_deref() == Some(place.as_str()) && s["id"] != old)
            .filter_map(|s| s["id"].as_str())
            .collect();
        match same.as_slice() {
            [one] => {
                self.places.lock().unwrap().remove(old);
                self.aliases.lock().unwrap().insert(old.to_string(), one.to_string());
                Some(one.to_string())
            }
            _ => None,
        }
    }

    /// Starts Studio's server, and again whenever it stops while the client is still there.
    fn start(self: &Arc<Self>) -> Result<(), String> {
        let mut command = match self.launch.split_first() {
            Some((program, arguments)) => {
                let mut command = Command::new(program);
                command.args(arguments);
                command
            }
            None => {
                let folder = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Roblox");
                let mut command = Command::new("cmd.exe");
                command.arg("/c").arg(folder.join("mcp.bat")).current_dir(folder);
                command
            }
        };
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        let from_server = child.stdout.take().unwrap();
        *self.server.lock().unwrap() = child.stdin.take();
        *self.child.lock().unwrap() = Some(child);
        let reader = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(from_server).lines().map_while(Result::ok) {
                if let Ok(message) = serde_json::from_str(&line) {
                    reader.server_says(message);
                }
            }
            reader.restart();
        });
        Ok(())
    }

    /// A new server, told what the old one was told: the client's `initialize`, then the requests
    /// it had not answered.
    fn restart(self: &Arc<Self>) {
        if self.server.lock().unwrap().is_none() {
            return; // The client has left.
        }
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.wait();
        }
        let mut wait = Duration::from_secs(1);
        loop {
            std::thread::sleep(wait);
            if self.server.lock().unwrap().is_none() {
                return;
            }
            if self.start().is_ok() {
                break;
            }
            wait = (wait * 2).min(Duration::from_secs(30));
        }
        if let Some(mut hello) = self.hello.lock().unwrap().clone() {
            hello["id"] = json!(format!("{OWN}hello"));
            self.to_server(&hello);
            self.to_server(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        }
        // A call that changes something may have run before the server stopped: it is not sent
        // twice, but answered with what happened.
        let pending = self.pending.lock().unwrap().clone();
        let readonly = self.readonly.lock().unwrap().clone();
        for (_, message) in pending {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            if message["method"] != "tools/call" || readonly.contains(name) {
                self.to_server(&message);
            } else {
                let text = format!(
                    "Studio's MCP server stopped while {name} was running and has been started again. It may or may not have run: check before trying again."
                );
                self.server_says(json!({"jsonrpc": "2.0", "id": message["id"], "result": {"content": [{"type": "text", "text": text}], "isError": true}}));
            }
        }
    }

    fn server_says(&self, mut message: Value) {
        if !message["id"].is_null() && message["method"].is_null() {
            let key = message["id"].to_string();
            let mut pending = self.pending.lock().unwrap();
            if let Some(k) = pending.iter().position(|(id, _)| *id == key) {
                let (_, asked) = pending.remove(k);
                drop(pending);
                if asked["params"]["name"] == "list_roblox_studios"
                    && let Some(text) = message["result"]["content"][0]["text"].as_str()
                {
                    self.remember_studios(text);
                }
            }
        }
        if let Some(id) = message["id"].as_str().filter(|id| id.starts_with(OWN)) {
            if let Some(send) = self.waiting.lock().unwrap().remove(id) {
                let _ = send.send(message);
            }
            return;
        }
        let mut lists = self.lists.lock().unwrap();
        if let Some(k) = lists.iter().position(|id| *id == message["id"]) {
            lists.remove(k);
            if let Some(tools) = message["result"]["tools"].as_array_mut() {
                let mut readonly = self.readonly.lock().unwrap();
                for tool in tools.iter().filter(|t| t["annotations"]["readOnlyHint"] == json!(true)) {
                    readonly.extend(tool["name"].as_str().map(str::to_string));
                }
                drop(readonly);
                add_tool(tools);
                life::add_tools(tools);
            }
        }
        drop(lists);
        self.to_client(&message);
    }
}

fn has_text(answer: &Value, text: &str) -> bool {
    answer["result"]["isError"] == json!(true) && answer["result"]["content"][0]["text"].as_str().is_some_and(|t| t.contains(text))
}

fn gone(answer: &Value) -> bool {
    has_text(answer, GONE)
}

fn moved_note(old: &str, now: &str) -> String {
    format!("Studio {old} was closed; this ran in {now}, which has the same place open. Use studio_id {now} from now on.")
}

/// A place by its id, or by its name when it has none.
fn place_key(studio: &Value) -> Option<String> {
    match studio["placeId"].as_u64() {
        Some(id) if id > 0 => Some(format!("place {id}")),
        _ => studio["name"].as_str().map(|name| format!("file {name}")),
    }
}

fn label(content: &mut Vec<Value>, views: &[View], view: &View) {
    if views.len() > 1 {
        content.push(json!({"type": "text", "text": view.label}));
    }
}

/// Sets the camera and waits until the frame after has been drawn, or a while when none are.
fn look(from: [f64; 3], to: [f64; 3]) -> String {
    let list = |p: [f64; 3]| format!("{},{},{}", p[0], p[1], p[2]);
    format!(
        "local c = workspace.CurrentCamera c.CFrame = CFrame.lookAt(Vector3.new({}), Vector3.new({})) c.Focus = CFrame.new({}) \
         local n, t = 0, os.clock() \
         local event = game:GetService(\"RunService\").PreRender:Connect(function() n += 1 end) \
         repeat task.wait() until n >= 2 or os.clock() - t > 0.5 event:Disconnect() return n",
        list(from),
        list(to),
        list(to)
    )
}

/// A picture once two in a row are alike, or the last one when that takes long.
fn settled(viewport: isize) -> Option<window::Picture> {
    let start = Instant::now();
    let mut last = window::grab(viewport)?;
    if last.blank() {
        return None;
    }
    while start.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(30));
        let next = window::grab(viewport)?;
        let same = next.same(&last);
        last = next;
        if same {
            break;
        }
    }
    Some(last)
}

fn add_tool(tools: &mut Vec<Value>) {
    if let Some(console) = tools.iter_mut().find(|t| t["name"] == "get_console_output") {
        if let Some(text) = console["description"].as_str() {
            console["description"] = json!(format!("{text} Lines given before are left out, and repeated lines are written once with a count."));
        }
        console["inputSchema"]["properties"]["all"] = json!({"type": "boolean", "description": "Give the whole output again, also the lines given before."});
    }
    let Some(one) = tools.iter_mut().find(|t| t["name"] == "screen_capture") else { return };
    if let Some(text) = one["description"].as_str() {
        one["description"] = json!(format!("{text} For several pictures use {MANY}, one call for all."));
    }
    let clean = json!({"type": "boolean", "description": "Leave out Studio's view cube and the popups of plugins. Slower, 0.4 s or more per picture."});
    one["inputSchema"]["properties"]["clean"] = clean.clone();
    let position = |text: &str| json!({"type": "array", "items": {"type": "number"}, "description": text});
    tools.push(json!({
        "name": MANY,
        "description": "Several screen captures in one call, much quicker than one call each. Each view may set the camera, which is put back afterwards.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "studio_id": {"type": "string", "description": "Selects Roblox Studio instance, use the list_roblox_studios tool to get available instances"},
                "clean": clean,
                "views": {
                    "type": "array", "minItems": 1, "maxItems": VIEWS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "label": {"type": "string", "description": "Name shown with the picture."},
                            "camera_position": position("Where the camera is: x, y, z. Without it, the view as it is."),
                            "look_at_position": position("What it looks at: x, y, z."),
                        },
                    },
                },
            },
            "required": ["studio_id", "views"],
        },
        "annotations": {"title": "Screen Captures", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    }));
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some(what @ ("install" | "uninstall")) => {
            if let Err(e) = install::run(what) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return;
        }
        Some("--help" | "-h") => {
            println!(
                "vroom-studio {}: Roblox Studio's MCP server, quicker and steadier for agents.\n\n\
                 vroom-studio install     copy to %LOCALAPPDATA%\\vroom and set up Claude Code, Codex and Cursor\n\
                 vroom-studio uninstall   point them back at Studio's own server\n\
                 vroom-studio [server...] run as the MCP server (what the clients start)",
                env!("CARGO_PKG_VERSION")
            );
            return;
        }
        _ => {}
    }
    window::prepare();
    let proxy = Arc::new(Proxy {
        launch: std::env::args().skip(1).collect(),
        server: Mutex::default(),
        child: Mutex::default(),
        hello: Mutex::default(),
        pending: Mutex::default(),
        studios: Mutex::default(),
        aliases: Mutex::default(),
        readonly: Mutex::default(),
        agent_plays: Mutex::default(),
        console: Mutex::default(),
        client: Mutex::new(std::io::stdout()),
        waiting: Mutex::default(),
        lists: Mutex::default(),
        places: Mutex::default(),
        meta: Mutex::new(Value::Null),
        next: AtomicU64::new(1),
    });
    if let Err(e) = proxy.start() {
        eprintln!("Studio's MCP server does not start: {e}");
        std::process::exit(1);
    }
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        if let Ok(message) = serde_json::from_str(&line) {
            proxy.client_says(message);
        }
    }
    // The client has left: so does the server, when its input ends.
    *proxy.server.lock().unwrap() = None;
    std::thread::sleep(Duration::from_secs(2));
    if let Some(mut child) = proxy.child.lock().unwrap().take() {
        let _ = child.kill();
    }
}
