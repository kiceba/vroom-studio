# vroom-studio

Roblox Studio's MCP server, quicker and steadier for AI agents. Part of the Vroom tools.

## Install

Download `vroom-studio.exe` from [Releases](https://github.com/kiceba/vroom-studio/releases) and run:

    vroom-studio install

It copies itself to `%LOCALAPPDATA%\vroom` and points the Roblox Studio server of Claude Code,
Codex and Cursor at it (each config backed up first, as `<file>.bak-vroom-studio`). Start new
sessions afterwards. `vroom-studio uninstall` points them back at Studio's own server.
Studio needs "Enable Studio as MCP server" on, as for Studio's own server.

## What it does


A program that stands between an MCP client and Roblox Studio's MCP server, and
makes screen captures quick and reliable. Studio answers only the last of several captures asked for
at once; a client that sends them in parallel waits for the others until they time out after five
minutes. Through the program they take turns, also between clients, and while a place is edited the
picture is read from the viewport's window, which may be behind others. `screen_captures` takes up to
24 views in one call and puts the camera back. Views in a window include Studio's view cube and
popups of plugins; `clean` asks Studio for the picture instead.

It also keeps agents working when Studio does not:

- **Studio's server stops** (Studio updated, closed, crashed): a new one is started and told the
  client's handshake again. Read-only calls in flight are sent again; a call that changes something
  is answered with a note that it may have run, so it is never done twice.
- **Studio reopened**, so its `studio_id` changed: a call with the old id goes to the Studio that
  has the same place open, and the answer gives the new id.
- **A playtest is running**, when Studio refuses every call for the place being edited: reads are
  answered from the running server, with a note. A change stops the playtest first if an agent
  started it; during the user's own playtest the answer says to ask the user.
- **The same log again**: `get_console_output` sends the last 20 KB of Studio's output on every
  call. Through the proxy only new lines come, a repeated line once with a count (`all: true` for
  everything): a second call went from 20 KB to 81 characters.

Agents can also start and stop Studio:

- `launch_studio`: a new Studio, on its start page, or straight into a place (`place_id`) or a
  place file (`file_path`). It returns once that Studio is connected with the place open (about
  15 s), with its `studio_id`.
- `restart_studio`: closes a Studio and opens it again on the same place or file, for example so
  it loads a plugin that was just installed (about 20 s). A place never saved comes back as the
  start page.
- `quit_studio`: closes a Studio.

Closing works like Studio's close button. With unsaved changes Studio asks whether to save, and
the **user** answers; the tool waits up to 2 minutes and then says what happened (closed, or
Cancel). When another Studio popup is open, it says so at once instead of waiting.

`test/mcp.py` talks MCP to the program, for trying tools by hand.

| | Studio | here |
| --- | --- | --- |
| One view, empty place | 0.42 s | 0.15 s |
| 6 views at once, empty place | hangs | 0.87 s, or 0.58 s as one call |
| 8 views, large place | 2.9 to 9.3 s | 1.0 to 1.2 s as one call |

Build it yourself with `cargo build --release`.
