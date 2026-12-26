"""Add the P0 fixture and a reproducible high-entropy file to a prepared test workspace."""
import argparse
import hashlib
import json
from pathlib import Path
import random


def prepare(source, root):
    if not (root / "prepared.json").exists() or (root / "host").exists():
        raise ValueError("use a fresh prepared workspace")
    report = json.loads((source / "report.json").read_text())
    if report["sample"] != "synthetic; opaque bytes; no Minecraft, HTTP or sockets":
        raise ValueError("expected the P0 synthetic sample")
    raw, = (source / "create-objects").glob("Raw-*-4096")
    data = raw.read_bytes()
    if len(data) != 4096:
        raise ValueError("unexpected P0 object")
    payload = random.Random(7919).randbytes(33 << 20)
    (root / "p0.bin").write_bytes(data)
    (root / "large.bin").write_bytes(payload)
    evidence = {"source": report, "p0Bytes": len(data), "p0Sha256": hashlib.sha256(data).hexdigest(),
                "largeBytes": len(payload), "largeSha256": hashlib.sha256(payload).hexdigest()}
    (root / "payload.json").write_text(json.dumps(evidence, indent=2))
    print("prepared P0 and 33MiB synthetic inputs", evidence["largeSha256"])


def verify(root):
    evidence = json.loads((root / "payload.json").read_text())
    http = [json.loads(row) for row in (root / "http.jsonl").read_text().splitlines()]
    uploads = [row for row in http if row.get("type") == "DMUP" and row["up"] > (32 << 20)]
    downloads = [row for row in http if row["endpoint"] == "entries" and row["down"] > (32 << 20)]
    if not uploads or not downloads:
        raise RuntimeError("no oversized upload or missing-object response")
    if "encoded patch exceeds history limit" not in (root / "dm-master.log").read_text(encoding="utf-8"):
        raise RuntimeError("gateway did not observe a history-limit fallback")
    for path in root.glob("round-*.json"):
        if evidence["largeSha256"] not in json.loads(path.read_text())["restored"]:
            raise RuntimeError(f"incorrect restored payload in {path}")
    result = {"uploadHttpBytes": sum(row["up"] for row in uploads),
              "downloadHttpBytes": sum(row["down"] for row in downloads),
              "oversizedUploads": len(uploads), "oversizedDownloads": len(downloads)}
    (root / "payload-result.json").write_text(json.dumps(result, indent=2))
    print(result)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", type=Path)
    parser.add_argument("--source", type=Path, help="P0 run-1 directory, for preparation only")
    args = parser.parse_args()
    if args.source:
        prepare(args.source, args.workspace)
    else:
        verify(args.workspace)
