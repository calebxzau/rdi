"""Compare complete reports captured with live.py on the same machine and workload."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import re
import statistics
import measure


def idle_traffic(guest):
    start, end, restored = (int((guest / ("away-" + key)).read_text()) for key in ("start", "end", "restored"))
    log = (guest / "logs/latest.log").read_text(encoding="utf-8", errors="replace")
    port = int(re.search(r"Connecting to 127[.]0[.]0[.]1, (\d+)", log)[1])
    recording, = (guest / "recordings").glob("*.jfr")
    # Exclude the two-second reporting delay. Compare equal-length windows,
    # and keep the first second of resynchronization separate.
    windows = {"away": (start + 3000, start + 11000), "restore": (end, end + 1000),
               "active": (end + 3000, end + 11000)}
    result = {"idle.pauseMs": end - start, "idle.restoreMs": restored - end}
    for event in measure.recording_events(recording):
        data = event["values"]
        if data.get("port") != port:
            continue
        when = datetime.fromisoformat(data["startTime"]).timestamp() * 1000
        for key, (begin, stop) in windows.items():
            if begin <= when < stop:
                for direction, field in (("up", "bytesWritten"), ("down", "bytesRead")):
                    metric = f"idle.{key}.{direction}"
                    result[metric] = result.get(metric, 0) + max(0, data.get(field, 0))
    if any(f"idle.{name}.down" not in result for name in windows):
        raise ValueError("incomplete idle recording")
    return result


def prefix(root, count):
    rounds = [json.loads((root / f"round-{n}.json").read_text()) for n in range(1, count + 1)]
    cutoff = rounds[-1]["joinedAtMs"]
    gateway = measure.analyze_gateway(root, rounds)
    gateway["relays"] = [row for row in gateway["relays"] if row["endMs"] <= cutoff]
    samples = [json.loads(line) for line in (root / "resources.jsonl").read_text().splitlines()]
    samples = [row for row in samples if row["timeMs"] <= cutoff]
    data = {"gateway": gateway, "processes": {},
            "totalRssPeak": max(sum(p["rss"] for p in row["processes"].values()) for row in samples),
            "dmBytesPeak": max(row["dmBytes"] for row in samples),
            "temporaryBytesPeak": max(row["temporaryBytes"] for row in samples)}
    for field in ("registerMs", "rejoinMs"):
        times = [r[field] for r in gateway["handoffs"]]
        data[field] = {"median": statistics.median(times), "max": max(times)}
    for pid in {str(p["pid"]) for row in samples for p in row["processes"].values()}:
        for path in root.glob(f"*/ipc-{pid}"):
            record = path.parent / "recordings" / (pid + ".jfr")
            if record.is_file() and record.stat().st_size:
                data["processes"][pid] = measure.recording(record, int(path.read_text()), cutoff)
            else:
                data["processes"][pid] = {"recordingMissing": True}
    return data, cutoff


def report(root, rounds):
    if rounds:
        data, cutoff = prefix(root, rounds)
    else:
        data = json.loads((root / "metrics.json").read_text())
        cutoff = None
    rows = [json.loads(line) for line in (root / "http.jsonl").read_text().splitlines()]
    if cutoff is not None:
        rows = [row for row in rows if row["endMs"] <= cutoff]
    result = {"totalRssPeak": data["totalRssPeak"], "dmBytesPeak": data["dmBytesPeak"]}
    if (root / "guest/away-restored").is_file():
        result.update(idle_traffic(root / "guest"))
    if "temporaryBytesPeak" in data:
        result["temporaryBytesPeak"] = data["temporaryBytesPeak"]
    for phase in ("rejoinMs", "registerMs"):
        if phase in data:
            for field, value in data[phase].items():
                result[f"{phase}.{field}"] = value
    for direction in ("up", "down"):
        result[f"http.{direction}"] = sum(row[direction] for row in rows)
        for tag in ("DMIN", "DMUP", "DMWD", "DMPT", "Current", "Manifest", "entries", "speedtest"):
            selected = [row for row in rows if row.get("type", row["endpoint"]) == tag]
            result[f"{tag}.{direction}"] = sum(row[direction] for row in selected)
    relays = data["gateway"]["relays"]
    for name in ("toHost", "toGuest"):
        result[f"gateway.{name}"] = sum(row[name] for row in relays)
    for metric in ("ipcRead", "ipcWritten", "gcEvents", "gcPauseMs"):
        values = [p.get(metric) for p in data["processes"].values()]
        if all(v is not None for v in values):
            result[metric] = sum(values)
    if all("gcHeapUsedPeak" in p for p in data["processes"].values()):
        result["gcHeapUsedPeak"] = max(p["gcHeapUsedPeak"] for p in data["processes"].values())
    frames = [int(ns) / 1e6 for path in root.glob("*/frames-*.csv")
              for ms, ns in (line.split(",") for line in path.read_text().splitlines())
              if cutoff is None or int(ms) <= cutoff]
    result["frameMs.median"] = statistics.median(frames)
    result["frameMs.p95"] = sorted(frames)[int(len(frames) * .95)]
    result["frameMs.max"] = max(frames)
    return result


def compare(before, after, rounds=None):
    if (before / "guest/away-restored").is_file() != (after / "guest/away-restored").is_file():
        raise ValueError("idle workload differs between runs")
    a = json.loads((before / "run.json").read_text())
    b = json.loads((after / "run.json").read_text())
    for field in ("players", "worldSeed", "networkBytesPerSecond"):
        if a[field] != b[field]:
            raise ValueError(f"{field} differs between runs")
    if not rounds and len(list(before.glob("round-*.json"))) != len(list(after.glob("round-*.json"))):
        raise ValueError("handoff counts differ")
    if not rounds and (before / "registry-fingerprint.txt").read_text() != (after / "registry-fingerprint.txt").read_text():
        raise ValueError("registry fingerprints differ")
    old, new = report(before, rounds), report(after, rounds)
    output = {}
    for key in sorted(old.keys() | new.keys()):
        previous, current = old.get(key), new.get(key)
        delta = current - previous if None not in (previous, current) else None
        output[key] = {"before": previous, "after": current, "delta": delta}
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    parser.add_argument("--rounds", type=int, help="compare only completed rounds, through the last rejoin")
    options = parser.parse_args()
    if options.rounds is not None and not 1 <= options.rounds <= 10:
        parser.error("--rounds must be between 1 and 10")
    print(json.dumps(compare(options.before, options.after, options.rounds), indent=2))
