"""A stdio MCP facade for one native research worker. Only exact tools and
fixed scope from the project's user-owned boundaries file are available.
The model never supplies a server command or credentials."""
import json
import os
import subprocess
import sys
from pathlib import Path

MAX_WIRE = 2 * 1024 * 1024


def write(stream, message):
    stream.write(json.dumps(message, separators=(",", ":")).encode() + b"\n")
    stream.flush()


def request(process, ident, method, params):
    write(process.stdin, dict(jsonrpc="2.0", id=ident, method=method, params=params))
    while True:
        line = process.stdout.readline(MAX_WIRE + 1)
        if not line or len(line) > MAX_WIRE:
            raise ValueError("source unavailable or response too large")
        reply = json.loads(line)
        if reply.get("id") == ident:
            if "result" not in reply:
                raise ValueError("source refused the lookup")
            return reply["result"]


def upstream(server, tool, args):
    config = json.loads(Path(sys.argv[2]).read_text())["mcpServers"][server]
    if config.get("type", "stdio") != "stdio":
        raise ValueError("only configured stdio sources are supported")
    env = dict(os.environ, **config.get("env", {}))
    with subprocess.Popen([config["command"], *config.get("args", [])], env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
        try:
            request(proc, 1, "initialize", dict(protocolVersion="2024-11-05",
                    capabilities={}, clientInfo=dict(name="project-research", version="1")))
            write(proc.stdin, dict(jsonrpc="2.0", method="notifications/initialized"))
            inventory = request(proc, 2, "tools/list", {})
            listed = next((entry for entry in inventory.get("tools", []) if entry.get("name") == tool), None)
            if listed is None or server == "bot-hq":
                raise ValueError("unavailable research source")
            # This particular connector predates MCP read-only annotations.
            known = server == "discord" and tool == "discord_get_messages"
            hints = listed.get("annotations") or {}
            if not known and (hints.get("readOnlyHint") is not True or hints.get("destructiveHint") is True):
                raise ValueError("source does not advertise a read-only tool")
            return request(proc, 3, "tools/call", dict(name=tool, arguments=args))
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()


def call(spec, args):
    if not isinstance(args, dict) or set(args) - set(spec["parameters"]):
        raise ValueError("unsupported arguments")
    if set(args) & set(spec["fixed"]):
        raise ValueError("scope is fixed")
    args = dict(args, **spec["fixed"])
    if spec["server"] == "discord" and spec["tool"] == "discord_get_messages":
        size = args.setdefault("limit", 5)
        if type(size) is not int or not 1 <= size <= 20:
            raise ValueError("message limit must be 1 through 20")
        if any(not isinstance(args[k], str) or not args[k].isdigit() for k in ("before","after") if k in args):
            raise ValueError("invalid Discord message cursor")
        if not str(args.get("channel_id", "")).isdigit() or "channel_id" not in spec["fixed"]:
            raise ValueError("a fixed channel is required")
    return upstream(spec["server"], spec["tool"], args)


def repo_lookup(snapshot, tool, args):
    files = snapshot["files"]
    path = args.get("path", "")
    if not isinstance(path, str):
        raise ValueError("invalid path")
    def lines_of(text):
        lines = text.split("\n")
        if lines and not lines[-1]:
            lines.pop()
        return [line.removesuffix("\r") for line in lines]

    if path.startswith("./"):
        path = path[2:]
    def under(name):
        return not path or name == path or name.startswith(path.rstrip("/") + "/")

    if tool == "repo_read":
        start = args.get("start_line", 1)
        if type(start) is not int or start < 1 or path not in files:
            raise ValueError("invalid file or line")
        lines = lines_of(files[path])
        rows = []
        remaining = 16000
        for n, line in enumerate(lines[start-1:start+149], start):
            if remaining <= 0:
                break
            shown = line[:min(remaining, 2000)]
            rows.append({"line": n, "text": shown, "clipped": len(shown) != len(line)})
            remaining -= len(shown) + 20
        value = {"path": path, "lines": rows, "total_lines": len(lines)}
    elif tool == "repo_list":
        names = [name for name in files if under(name)]
        value = {"paths": names[:200], "more": len(names) > 200}
    elif tool == "repo_search":
        pattern = args.get("pattern")
        if not isinstance(pattern, str) or not 0 < len(pattern) <= 1024:
            raise ValueError("invalid pattern")
        hits = []
        for name, text in files.items():
            if not under(name):
                continue
            for n, line in enumerate(lines_of(text), 1):
                pos = line.find(pattern)
                if pos >= 0:
                    hits.append({"path": name, "line": n, "excerpt": line[max(0,pos-80):pos+320]})
                    if len(hits) == 40:
                        break
            if len(hits) == 40:
                break
        value = {"hits": hits, "limit_reached": len(hits) == 40}
    else:
        raise ValueError("unexpected repository tool")
    value["skipped_files"] = snapshot["skipped"]
    return {"content": [{"type":"text","text":json.dumps(value)}]}


def main():
    rules = json.loads(Path(sys.argv[1]).read_text())
    snapshot = json.loads(Path(sys.argv[3]).read_text()) if len(sys.argv) == 4 else None
    for line in sys.stdin.buffer:
        msg = json.loads(line)
        if "id" not in msg:
            continue
        method = msg.get("method")
        if method == "initialize":
            result = dict(protocolVersion="2024-11-05", capabilities={"tools": {}},
                          serverInfo={"name": "project-research", "version": "1"})
        elif method == "tools/list":
            result = {"tools": [dict(name=name, description=spec["description"],
                        inputSchema={"type":"object","properties":spec["parameters"],"additionalProperties":False})
                        for name, spec in rules.items()]}
        elif method == "tools/call":
            try:
                params = msg["params"]
                spec = rules[params["name"]]
                args = params.get("arguments", {})
                if snapshot is not None:
                    if not isinstance(args, dict) or set(args) - set(spec["parameters"]):
                        raise ValueError("unexpected repository parameters")
                    result = repo_lookup(snapshot, params["name"], args)
                else:
                    result = call(spec, args)
                if not result.get("isError"):
                    with (Path(sys.argv[1]).parent / "sources-used").open("a") as audit:
                        audit.write(params["name"] + "\n")
            except Exception:
                result = {"isError":True,"content":[{"type":"text","text":"Source read failed or was outside the configured project scope."}]}
        elif method == "ping":
            result = {}
        else:
            write(sys.stdout.buffer,dict(jsonrpc="2.0",id=msg["id"],error={"code":-32601,"message":"unavailable"}))
            continue
        write(sys.stdout.buffer,dict(jsonrpc="2.0",id=msg["id"],result=result))


if __name__ == "__main__":
    main()
