"""Aggregate completed historical requests and game relays without exporting identities."""
import argparse
from datetime import datetime
import hashlib
import json
import math
from pathlib import Path
import re
import statistics


def distribution(values):
    ordered = sorted(values)
    return {
        "n": len(ordered),
        "min": ordered[0],
        "median": statistics.median(ordered),
        "p95": ordered[math.ceil(0.95 * len(ordered)) - 1],
        "p99": ordered[math.ceil(0.99 * len(ordered)) - 1],
        "max": ordered[-1],
    }


def report(root):
    checksums = {}
    for line in (root / "SHA256SUMS").read_text().splitlines():
        digest, path = line.split(maxsplit=1)
        checksums[path] = digest

    def read(path):
        content = (root / path).read_bytes()
        if hashlib.sha256(content).hexdigest() != checksums[path]:
            raise ValueError(f"archive checksum mismatch: {path}")
        return content.decode("utf-8")

    uploads, probes, relays = [], [], []
    overlap = {"DMUP": 0, "speedtest": 0}
    cases = ("cg3", "cg4", "cg10", "cg11", "cg12", "dm46", "dm54", "dm55", "dm56")
    for case in cases:
        requests = []
        for line in read(f"evidence/{case}/http.jsonl").splitlines():
            row = json.loads(line)
            if row["status"] != 200:
                continue
            if row.get("type") == "DMUP":
                uploads.append(row)
                requests.append(row)
            elif row.get("type") == "speedtest" and row["endpoint"] == "upload":
                probes.append(row)
                requests.append(row)
        if case == "dm46":
            continue
        spans = []
        log = read(f"evidence/{case}/dm-gateway.log")
        for line in re.sub(r"\x1b\[[0-9;]*m", "", log).splitlines():
            if "guest relay traffic" in line:
                fields = dict(re.findall(r"(\w+)=([\w-]+)", line))
                relays.append({k: int(fields[k]) for k in ("elapsed_ms", "to_guest", "to_host")})
                end = int(datetime.fromisoformat(line.split()[0]).timestamp() * 1000)
                spans.append((end - int(fields["elapsed_ms"]), end))
        for row in requests:
            if any(row["startMs"] <= end and row["endMs"] >= start for start, end in spans):
                overlap[row["type"]] += 1

    sustained = [r for r in relays if r["elapsed_ms"] >= 75000]
    result = {
        "cases": cases,
        "DMUP_http_up_B": distribution([r["up"] for r in uploads]),
        "DMUP_http_ms": distribution([r["endMs"] - r["startMs"] for r in uploads]),
        "probe_http_up_B": distribution([r["up"] for r in probes]),
        "probe_http_ms": distribution([r["endMs"] - r["startMs"] for r in probes]),
        "requests_overlapping_relay": overlap,
        "relays": len(relays),
        "sustained_ms": distribution([r["elapsed_ms"] for r in sustained]),
    }
    for field in ("to_guest", "to_host"):
        result[field + "_B"] = distribution([r[field] for r in sustained])
        result[field + "_B_per_s"] = distribution([
            round(r[field] * 1000 / r["elapsed_ms"], 1) for r in sustained
        ])
    heavy = [json.loads(line) for line in read("evidence/cg9/http.jsonl").splitlines()]
    result["cg9_DMUP_http_up_B"] = [r["up"] for r in heavy if r.get("type") == "DMUP"]
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    print(json.dumps(report(parser.parse_args().archive), indent=2))
