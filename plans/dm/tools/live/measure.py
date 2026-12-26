"""Sample the local test process tree and summarize the JVM recordings."""
from collections import defaultdict
import ctypes
from ctypes import wintypes
from datetime import datetime
import json
import re
import statistics
import subprocess
import threading
import time


class Memory(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (field, ctypes.c_size_t) for field in ("peak", "rss", "peakPool", "pool", "peakNonpaged",
                                              "nonpaged", "pagefile", "peakPagefile")]


class Io(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint64) for name in ("reads", "writes", "other", "read", "written", "otherSize")]


def process(pid):
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.OpenProcess.restype = wintypes.HANDLE
    api.CloseHandle.argtypes = [wintypes.HANDLE]
    api.GetProcessIoCounters.argtypes = [wintypes.HANDLE, ctypes.POINTER(Io)]
    api.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(Memory), wintypes.DWORD]
    handle = api.OpenProcess(0x1000, False, pid)
    if not handle:
        return None
    try:
        memory = Memory()
        io = Io()
        if not api.K32GetProcessMemoryInfo(handle, ctypes.byref(memory), ctypes.sizeof(memory)):
            return None
        if not api.GetProcessIoCounters(handle, ctypes.byref(io)):
            return None
        return {"rss": memory.rss, "read": io.read, "written": io.written}
    finally:
        api.CloseHandle(handle)


def files_size(path):
    total = 0
    for entry in path.rglob("*"):
        try:
            if entry.is_file():
                total += entry.stat().st_size
        except FileNotFoundError:
            continue
    return total


def sample(root, roles, launcher, services, stop):
    with (root / "resources.jsonl").open("w") as stream:
        while not stop.is_set():
            pids = {"launcher": launcher.pid, **{name: p.pid for name, p in services.items()}}
            journal = root / "running_games.json"
            if journal.exists():
                try:
                    games = json.loads(journal.read_text(encoding="utf-8"))["games"]
                    pids.update({game["title"]: game["pid"] for game in games if game["pid"]})
                except (FileNotFoundError, PermissionError, json.JSONDecodeError):
                    continue
            processes = {name: {"pid": pid, **counters} for name, pid in pids.items()
                         if (counters := process(pid)) is not None}
            paths = [root / role / "rdi" / "dm" for role in roles]
            scratch = [path for role in roles for path in (root / role).glob("dm-*-*")]
            for dm in paths:
                for pattern in ("create-*", "cache/*/*/*/staging", "cache/*/*/*/capture-*",
                                "hosting/*/pending-upload", "hosting/*/staging", "hosting/*/incoming"):
                    scratch.extend(dm.glob(pattern))
            report = {"timeMs": time.time_ns() // 1_000_000, "processes": processes,
                      "dmBytes": sum(files_size(path) for path in paths),
                      "temporaryBytes": sum(files_size(path) for path in scratch)}
            stream.write(json.dumps(report) + "\n")
            stream.flush()
            stop.wait(1)


def run(root, roles, args, env, services):
    child = subprocess.Popen(args, cwd=root, env=env)
    stop = threading.Event()
    sampler = threading.Thread(target=sample, args=(root, roles, child, services, stop))
    sampler.start()
    try:
        child.wait()
    finally:
        stop.set()
        sampler.join()
    return child


def frames(path):
    times = sorted(int(line.split(",")[1]) / 1e6 for line in path.read_text().splitlines())
    return {"frames": len(times), "medianMs": statistics.median(times),
            "p95Ms": times[int(len(times) * .95)], "maxMs": times[-1]}


def recording_events(jfr):
    args = ["jfr", "print", "--json", "--events",
            "jdk.GarbageCollection,jdk.GCHeapSummary,jdk.SocketRead,jdk.SocketWrite", str(jfr)]
    return json.loads(subprocess.check_output(args))["recording"]["events"]


def recording(jfr, ipc, through_ms=None):
    count = defaultdict(int)
    for event in recording_events(jfr):
        data = event["values"]
        if through_ms is not None and datetime.fromisoformat(data["startTime"]).timestamp() * 1000 > through_ms:
            continue
        if event["type"] == "jdk.GarbageCollection":
            count["gcEvents"] += 1
            pause = data["sumOfPauses"]
            if pause.startswith("PT") and pause.endswith("S"):
                count["gcPauseMs"] += float(pause[2:-1]) * 1000
        elif event["type"] == "jdk.GCHeapSummary":
            count["gcHeapUsedPeak"] = max(count["gcHeapUsedPeak"], data["heapUsed"])
        elif data["port"] == ipc:
            if event["type"] == "jdk.SocketRead":
                count["ipcRead"] += data["bytesRead"]
            else:
                count["ipcWritten"] += data["bytesWritten"]
    return dict(count)


def analyze_gateway(root, rounds):
    log = (root / "dm-gateway.log").read_text(encoding="utf-8")
    registered, ended = {}, {}
    traffic = []
    for line in re.sub(r"\x1b\[[0-9;]*m", "", log).splitlines():
        if "session=" not in line:
            continue
        fields = dict(re.findall(r"(\w+)=([\w-]+)", line))
        session = fields["session"]
        when = int(datetime.fromisoformat(line.split()[0]).timestamp() * 1000)
        if "host registered" in line:
            registered[session] = when
        elif "host session ended" in line:
            ended[session] = when
        elif "guest relay traffic" in line:
            traffic.append({"session": session, "connection": int(fields["connection"]),
                            "toHost": int(fields["to_host"]), "toGuest": int(fields["to_guest"]),
                            "elapsedMs": int(fields["elapsed_ms"]), "endMs": when})
    if not rounds:
        pressure = json.loads((root / "pressure.json").read_text())
        guests = [r for r in traffic if r["session"] == pressure["gateway"] and r["elapsedMs"] > 75000]
        if len({r["connection"] for r in guests}) != 8:
            raise RuntimeError("expected eight sustained guest relays")
    handoffs = []
    for index, row in enumerate(rounds):
        session = row["gateway"]
        next_session = rounds[index + 1]["gateway"] if index + 1 < len(rounds) else next(
            item for item, when in registered.items() if when > ended[session])
        handoffs.append({"old": session, "new": next_session,
                         "registerMs": registered[next_session] - ended[session],
                         "rejoinMs": row["joinedAtMs"] - registered[next_session]})
    return {"registrations": registered, "ended": ended, "relays": traffic, "handoffs": handoffs}


def summarize(root, roles):
    rows = [json.loads(row) for row in (root / "resources.jsonl").read_text().splitlines()]
    result = {"totalRssPeak": max(sum(p["rss"] for p in row["processes"].values()) for row in rows),
              "dmBytesPeak": max(row["dmBytes"] for row in rows), "samples": len(rows),
              "processes": {}}
    peaks = {}
    for row in rows:
        for process in row["processes"].values():
            peaks[process["pid"]] = process
    result["sampledIo"] = {key: sum(p[key] for p in peaks.values()) for key in ("read", "written")}
    if "temporaryBytes" in rows[0]:
        result["temporaryBytesPeak"] = max(row["temporaryBytes"] for row in rows)
    rounds = [json.loads(p.read_text()) for p in sorted(root.glob("round-*.json"),
              key=lambda path: int(path.stem.split("-")[1]))]
    result["gateway"] = analyze_gateway(root, rounds)
    if rounds:
        for field in ("registerMs", "rejoinMs"):
            times = [r[field] for r in result["gateway"]["handoffs"]]
            result[field] = {"median": statistics.median(times), "max": max(times)}
    http = [json.loads(line) for line in (root / "http.jsonl").read_text().splitlines()]
    result["http"] = {}
    for row in http:
        bucket = result["http"].setdefault(row.get("type", row["endpoint"]), {"up": 0, "down": 0, "count": 0})
        bucket["up"] += row["up"]
        bucket["down"] += row["down"]
        bucket["count"] += 1
    for role in roles:
        for path in (root / role).glob("frames-*.csv"):
            pid = path.stem.split("-")[1]
            record = root / role / "recordings" / (pid + ".jfr")
            values = {"role": role, **frames(path)}
            if record.is_file() and record.stat().st_size:
                values.update(recording(record, int((root / role / ("ipc-" + pid)).read_text())))
            else:
                values["recordingMissing"] = True
            result["processes"][pid] = values
    (root / "metrics.json").write_text(json.dumps(result, indent=2))
