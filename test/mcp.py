# Talks MCP to a vroom-studio.exe: python -u test/mcp.py <vroom-studio.exe> '[["tool", {args}], ...]'
# An argument "$id" is the last studio_id an answer named.
import json, subprocess, sys, threading, queue, time
exe, calls = sys.argv[1], json.loads(sys.argv[2])
p = subprocess.Popen([exe], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding='utf-8')
q = queue.Queue()
threading.Thread(target=lambda: [q.put(json.loads(l)) for l in p.stdout], daemon=True).start()
def send(m): p.stdin.write(json.dumps(m) + "\n"); p.stdin.flush()
def wait(i, t=400):
    end = time.time() + t
    while time.time() < end:
        try: m = q.get(timeout=1)
        except queue.Empty: continue
        if m.get("id") == i: return m
send({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
print("init", bool(wait(0)))
send({"jsonrpc":"2.0","method":"notifications/initialized"})
send({"jsonrpc":"2.0","id":1,"method":"tools/list"})
names = [t["name"] for t in wait(1)["result"]["tools"]]
print("tools have life:", [n for n in names if n.endswith("_studio")])
state = {}
for k, (name, args) in enumerate(calls, start=2):
    args = {a: (state.get(v[1:]) if isinstance(v, str) and v.startswith("$") else v) for a, v in args.items()}
    t = time.time(); send({"jsonrpc":"2.0","id":k,"method":"tools/call","params":{"name":name,"arguments":args}})
    r = wait(k)["result"]; text = "".join(c.get("text","") for c in r["content"])
    import re; m = re.search(r"studio_id ([0-9a-f-]{36})", text)
    if m: state["id"] = m.group(1)
    print(f"--- {name} {args} ({time.time()-t:.1f} s) error={r.get('isError')}\n{text[:600]}")
p.stdin.close()
