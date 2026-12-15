# studio-mcp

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

| | Studio | here |
| --- | --- | --- |
| One view, empty place | 0.42 s | 0.15 s |
| 6 views at once, empty place | hangs | 0.87 s, or 0.58 s as one call |
| 8 views, large place | 2.9 to 9.3 s | 1.0 to 1.2 s as one call |

```
cargo build --release
claude mcp add Roblox_Studio -- <path>/studio-mcp.exe
```
