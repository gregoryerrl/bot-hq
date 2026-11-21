"""Isolated MCP source used in the ignored native research trial."""
import json
from pathlib import Path
import sys
import time

root = Path(sys.argv[1])
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    if req["method"] == "initialize":
        result = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}
    elif req["method"] == "tools/list":
        result = {"tools":[{"name":"fixture_read","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":True}}]}
    elif req["method"] == "tools/call" and req["params"] == {"name":"fixture_read","arguments":{"project":"pilot"}}:
        (root/"source-entered").write_text("received")
        deadline = time.monotonic() + 120
        while not (root/"source-release").exists() and time.monotonic() < deadline:
            time.sleep(0.2)
        done = (root/"source-release").exists()
        result = {"isError":not done,"content":[{"type":"text","text":sys.argv[2] if done else "source timed out"}]}
    else:
        result = {"isError":True,"content":[{"type":"text","text":"unexpected call"}]}
    print(json.dumps({"jsonrpc":"2.0","id":req["id"],"result":result}),flush=True)
