"""Prepare a private exit regression fixture before a new Live campaign."""
import argparse
import hashlib
import json
import re
from pathlib import Path

from live_gate import identity, read, require

ROOT = Path(__file__).resolve().parents[2]


def select_historical(anchor, history):
    """Keep previously unresolved identities that still completed a real handshake."""
    missing = {identity(n) for scan in history for n in scan if not n.get("_exit")}
    eligible = {identity(n): n for n in anchor if identity(n) in missing}
    require(len(eligible) >= 21, "fewer than 21 distinct historical failures")
    return [
        {k: v for k, v in eligible[key].items() if not k.startswith("_")}
        for key in sorted(eligible)[:21]
    ]


def freeze(root, anchor_name, cutoff, write=False):
    require(re.fullmatch(r"\d{8}-\d{4}", anchor_name), "invalid production run")
    require(re.fullmatch(r"\d{8}-\d{6}", cutoff), "invalid UTC cutoff")
    runs = root / "data/runs"
    anchor = runs / anchor_name / "scan.json"
    compare = root / "data/compare"
    paths = sorted(p for p in runs.glob("*/scan.json")
                   if re.fullmatch(r"\d{8}-\d{4}.*", p.parent.name)
                   and p.parent.name <= anchor_name)
    paths += sorted(p for p in compare.glob("live-*/trial/runs/live/scan.json")
                    if p.relative_to(compare).parts[0] < "live-" + cutoff)
    require(anchor in paths, "production anchor missing")
    folder = compare / "exit-fixtures" / anchor_name[:8]
    inputs = {}

    def history():
        for path in paths:
            raw = path.read_bytes()
            inputs[str(path.relative_to(root))] = hashlib.sha256(raw).hexdigest()
            yield json.loads(raw)

    nodes = select_historical(read(anchor), history())
    raw = (json.dumps(nodes, sort_keys=True, ensure_ascii=False, indent=2) + "\n").encode()
    digest = hashlib.sha256(raw).hexdigest()
    if write:
        # Never overwrite a frozen input or edit the gate's trusted digest.
        folder.mkdir(parents=True, exist_ok=False)
        (folder / "pool.json").write_bytes(raw)
        manifest = dict(anchor=str(anchor.relative_to(root)), before_utc=cutoff,
                        sha256=digest, inputs=inputs)
        (folder / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf8")
    elif (folder / "pool.json").exists():
        require((folder / "pool.json").read_bytes() == raw, "frozen sample changed")
    return digest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--anchor", required=True, help="Production run YYYYMMDD-HHMM")
    parser.add_argument("--before-utc", required=True, help="Exclusive Live cutoff YYYYMMDD-HHMMSS")
    parser.add_argument("--write", action="store_true", help="Create a new private fixture")
    args = parser.parse_args()
    print(freeze(ROOT, args.anchor, args.before_utc, args.write))
