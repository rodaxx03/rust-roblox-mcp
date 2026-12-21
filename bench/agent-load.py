import json, subprocess, sys, time
# An agent-like workload through a relay server: one call every GAP seconds
# for DURATION seconds; prints the latency of each call.
exe, gap, duration = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
p = subprocess.Popen([exe, "--official", "off", "--background-studio", "off"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
n = 0
def rpc(m, params):
    global n
    n += 1
    p.stdin.write((json.dumps({"jsonrpc": "2.0", "id": n, "method": m, "params": params}) + "\n").encode()); p.stdin.flush()
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == n:
            return r
rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "load", "version": "1"}})
calls = [("get", {"path": "Workspace.P100", "props": ["Position"]}),
         ("exec", {"code": "local n = 0 for _, d in ipairs(workspace:GetChildren()) do n += 1 end return n"}),
         ("set", {"path": "Workspace.P100", "props": {"Transparency": 0.1}}),
         ("find", {"class": "BasePart", "name": "P10", "limit": 5})]
lat = []
start = time.time()
i = 0
while time.time() - start < duration:
    name, args = calls[i % len(calls)]
    t = time.perf_counter()
    r = rpc("tools/call", {"name": name, "arguments": args})
    ms = (time.perf_counter() - t) * 1000
    err = r.get("result", {}).get("isError", False)
    lat.append(ms)
    i += 1
    time.sleep(gap)
lat.sort()
print(f"calls={len(lat)} median={lat[len(lat)//2]:.1f}ms p90={lat[int(len(lat)*0.9)]:.1f}ms max={lat[-1]:.1f}ms", flush=True)
