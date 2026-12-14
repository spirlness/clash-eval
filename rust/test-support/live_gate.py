"""Offline acceptance of one isolated maintain --apply and two fixed AB/BA pairs.

The CLI returns nonzero on incomplete evidence or any failed gate. Raw inputs
are private. Only counts, region codes, times and binary hashes leave this tool.
"""
import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

EXIT_DIGEST = "926df984d8f140e27da12491979ecdd866306395fbea2c35b59355ba2c84592f"
SITES = {"gstatic": 204, "google": 204, "cf": 200}
ORDER = ("q1A", "q2B", "q3B", "q4A")


def read(path):
    return json.loads(path.read_bytes())


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def identity(node):
    clean = {k: v for k, v in node.items() if not k.startswith("_") and k != "name"}
    clean["server"] = str(clean.get("server", "")).lower()
    try:
        clean["port"] = int(float(clean.get("port", 0)))
    except (ValueError, TypeError, OverflowError):
        clean["port"] = 0
    if isinstance(clean.get("uuid"), str):
        clean["uuid"] = clean["uuid"].translate(str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz"))
    if clean.get("type") in ("trojan", "vless", "vmess") and clean.get("network") == "tcp":
        del clean["network"]
    return hashlib.sha256(json.dumps(clean, sort_keys=True).encode()).digest()


def results(nodes):
    passed = {}
    seen = set()
    for node in nodes:
        key = identity(node)
        require(key not in seen, "duplicate verification identity")
        seen.add(key)
        actual = node["_https"]
        ok = all(actual.get(site, [None])[0] == code for site, code in SITES.items())
        require(node["_https_ok"] is ok, "HTTPS evidence mismatch")
        if ok:
            cc = node.get("_exit") or "?"
            require(isinstance(cc, str) and re.fullmatch(r"[A-Z]{2}|\?", cc), "invalid region")
            passed[key] = cc
    return seen, passed


def quality(samples):
    a1, b1, b2, a2 = samples
    stable = a1.keys() & a2.keys()
    covered = b1.keys() | b2.keys()
    regions = (set(a1.values()) & set(a2.values())) - {"?"}
    lost = regions - set(b1.values()) - set(b2.values())
    return {
        "baseline_nonempty": bool(stable and regions),
        "no_count_loss": len(b1) + len(b2) >= len(a1) + len(a2),
        "stable_nodes_retained": not stable - covered,
        "stable_regions_retained": not lost,
    }


def within_deadline(wall, duration_ms):
    require(0 < wall and abs(wall - duration_ms / 1000) < 5, "inconsistent timer")
    return wall < 420 and 0 < duration_ms < 420000


def exit_check(folder, rows):
    """Replay the same 21 historically unresolved connections in both orders."""
    trials = []
    frozen = (folder / "missing1A" / "pool.json").read_bytes()
    digest = hashlib.sha256(frozen).hexdigest()
    require(digest == EXIT_DIGEST,
            "different historical exit cohort")
    ids = {identity(n) for n in json.loads(frozen)}
    require(len(ids) == 21 and len(rows) == 4, "missing fixed exit replay")
    for i, (side, row) in enumerate(zip("ABBA", rows), 1):
        name = f"missing{i}{side}"
        require(row["slot"] == name and row["stage"] == "scan" and row["side"] == side
                and row["rc"] == 0 and row["unchanged"] and not row["fallback"],
                "invalid exit replay")
        require((folder / name / "pool.json").read_bytes() == frozen, "different exit input")
        scanned = read(folder / name / "scan.json")
        require(len(scanned) == len({identity(n) for n in scanned}) == row["count"]
                and all(identity(n) in ids for n in scanned), "unexpected exit sample")
        trials.append({identity(n) for n in scanned if isinstance(n.get("_exit"), str) and re.fullmatch("[A-Z]{2}", n["_exit"])})
    return exit_retention(trials, digest)


def exit_retention(trials, digest):
    stable = trials[0] & trials[3]
    kept = stable & (trials[1] | trials[2])
    return dict(detected=list(map(len, trials)), stable=len(stable), retained=len(kept),
                fixed_sha256=digest)


def evaluate(folder):
    root = folder.parent
    summary_dir = folder / "runs" / "live"
    summary = read(summary_dir / "summary.json")
    require(all(s["status"] == "success" for s in summary["stages"]), "failed stage")
    phases = [s["name"] for s in summary["stages"]]
    require(phases == ["recover", "prepare", "fetch", "pool", "scan", "verify", "phone", "pc"],
            "incomplete maintenance")
    require(summary["mode"] == "daily" and summary["status"] == "success"
            and summary["apply"] and summary["pc_applied"] and summary["phone_published"]
            and not summary["preview"], "requires a full daily apply")
    require(not (folder / "tun-recovery.json").exists(), "TUN recovery pending")
    journals = list((folder / "backups").glob("*/apply-journal.json"))
    require(len(journals) == 1 and read(journals[0])["state"] == "committed",
            "expected one committed PC transaction")
    require((folder / "profile.yaml").read_bytes() == (folder / "subscription.yaml").read_bytes(),
            "different PC subscription and profile")
    require((folder / "phone" / ".cnodes-current").is_file(), "phone pointer missing")
    counts = summary["counts"]
    scan = read(summary_dir / "scan-metrics.json")
    require(scan["candidates"] == 6144, "daily budget changed")
    all_ids, all_pass = results(read(summary_dir / "verified.json"))
    require(counts["verified"] == len(all_ids) and counts["https_ok"] == len(all_pass)
            and counts["phone_nodes"] > 0 and counts["online_nodes"] > 0, "invalid selection counts")
    rows = [json.loads(line) for line in (root / "metrics.jsonl").read_text().splitlines()]
    begin = next(i for i, row in enumerate(rows) if row["slot"] == folder.name)
    paired = rows[begin:begin + 5]
    require([r["slot"] for r in paired] == [folder.name, *ORDER], "missing or reordered trials")
    require([r["side"] for r in paired] == list("BABBA")
            and [r["stage"] for r in paired] == ["maintain"] + ["verify"] * 4,
            "unexpected binary sequence")
    require(all(r["rc"] == 0 and r["unchanged"] and not r.get("fallback", False)
                for r in paired), "execution or recovery failure")
    fixed = (folder / ORDER[0] / "scan.json").read_bytes()
    inputs = json.loads(fixed)
    expected = {identity(n): n.get("_exit") or "?" for n in inputs}
    require(len(expected) == len(inputs) >= 30 and expected.keys() <= all_ids,
            "insufficient or unrelated fixed sample")
    samples = []
    for slot, row in zip(ORDER, paired[1:]):
        require((folder / slot / "scan.json").read_bytes() == fixed, "different inputs")
        seen, passed = results(read(folder / slot / "verified.json"))
        require(seen == expected.keys() and all(expected[k] == v for k, v in passed.items())
                and len(passed) == row["passed"], "unexpected sample or quality data")
        samples.append(passed)
    wall = paired[0]["seconds"]
    gates = quality(samples)
    exits = exit_check(folder, rows[begin + 5:begin + 9])
    gates["stable_exits_retained"] = 0 < exits["stable"] == exits["retained"]
    gates["under_420_seconds"] = within_deadline(wall, summary["duration_ms"])
    return dict(accepted=all(gates.values()), gates=gates, seconds=wall, exit_replay=exits,
                stages_ms={s["name"]: s["duration_ms"] for s in summary["stages"]},
                counts=counts, regions=sorted(set(all_pass.values()) - {"?"}),
                peak_mib=paired[0]["peakMiB"], fixed=len(inputs),
                order="ABBA", passed=list(map(len, samples)),
                stable=len(samples[0].keys() & samples[-1].keys()),
                retained=len((samples[0].keys() & samples[-1].keys())
                             & (samples[1].keys() | samples[2].keys())),
                fixed_regions=[sorted(set(sample.values()) - {"?"}) for sample in samples],
                verify_s=[r["seconds"] for r in paired[1:]],
                binaries=read(root / "baseline.json")["programs"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    try:
        report = evaluate(args.folder)
    except (OSError, ValueError, KeyError, IndexError, TypeError, StopIteration) as exc:
        sys.exit(f"invalid evidence: {exc}")
    print(json.dumps(report, indent=2))
    sys.exit(0 if report["accepted"] else 1)
