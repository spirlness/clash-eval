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

LEGACY_EXIT_DIGEST = "926df984d8f140e27da12491979ecdd866306395fbea2c35b59355ba2c84592f"
EXIT_DIGEST = "649632d92a91a75715688b98cc6f7f135f1e441d4422cb0ce2f44b200310668e"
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


def repeatability(samples, count):
    """Report both trials separately. Preserve the historical union gates."""
    a1, b1, b2, a2 = samples
    stable = a1.keys() & a2.keys()
    n = len(stable)
    kept = [len(stable & b.keys()) for b in (b1, b2)]
    both = stable & b1.keys() & b2.keys()
    both_candidates = b1.keys() & b2.keys()
    baseline_regions = {k: a1[k] for k in stable if a1[k] == a2[k] and a1[k] != "?"}
    regions = (set(a1.values()) & set(a2.values())) - {"?"}
    return {
        "input": count,
        "baseline_stable": n,
        "small_sample": n < 10,
        "detected": list(map(len, samples)),
        "candidate_kept": kept,
        "candidate_rates": [k / n if n else None for k in kept],
        "both_kept": len(both),
        "both_rate": len(both) / n if n else None,
        "changed_region_between_candidates": sum(b1[k] != b2[k] for k in both_candidates),
        "changed_region_from_baseline": [
            sum(b[k] != cc for k, cc in baseline_regions.items() if k in b)
            for b in (b1, b2)
        ],
        "missing_regions": [sorted(regions - set(b.values())) for b in (b1, b2)],
    }


def pinned_exit_digest(manifest):
    # Only the original trials predate the explicit pin in baseline.json.
    digest = manifest.get("exit_fixture_sha256", LEGACY_EXIT_DIGEST)
    require(digest in (LEGACY_EXIT_DIGEST, EXIT_DIGEST), "unregistered exit fixture")
    return digest


def exit_check(folder, rows, prefix="missing", expected_digest=EXIT_DIGEST):
    """Replay the same 21 historically unresolved connections in both orders."""
    trials = []
    regions = []
    unknown = []
    frozen = (folder / f"{prefix}1A" / "pool.json").read_bytes()
    digest = hashlib.sha256(frozen).hexdigest()
    require(digest == expected_digest,
            "different historical exit cohort")
    ids = {identity(n) for n in json.loads(frozen)}
    require(len(ids) == len(json.loads(frozen)) and len(rows) == 4
            and (len(ids) == 21 if prefix == "missing" else 0 < len(ids) <= 21),
            "missing fixed exit replay")
    for i, (side, row) in enumerate(zip("ABBA", rows), 1):
        name = f"{prefix}{i}{side}"
        require(row["slot"] == name and row["stage"] == "scan" and row["side"] == side
                and row["rc"] == 0 and row["unchanged"] and not row["fallback"],
                "invalid exit replay")
        require((folder / name / "pool.json").read_bytes() == frozen, "different exit input")
        scanned = read(folder / name / "scan.json")
        require(len(scanned) == len({identity(n) for n in scanned}) == row["count"]
                and all(identity(n) in ids for n in scanned), "unexpected exit sample")
        resolved = {identity(n): n["_exit"] for n in scanned
                    if isinstance(n.get("_exit"), str) and re.fullmatch("[A-Z]{2}", n["_exit"])}
        regions.append(resolved)
        trials.append(set(resolved))
        unknown.append((len(scanned) - len(resolved)) / len(scanned) if scanned else None)
    return dict(exit_retention(trials, digest), repeatability=repeatability(regions, len(ids)),
                scanned=[r["count"] for r in rows], unknown_rates=unknown)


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
    original = ["recover", "prepare", "fetch", "pool", "scan", "verify", "phone", "pc"]
    require(phases in [original, original[:4] + ["candidates"] + original[4:]],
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
    manifest_data = read(root / "baseline.json")
    exits = exit_check(folder, rows[begin + 5:begin + 9],
                       expected_digest=pinned_exit_digest(manifest_data))
    recent = None
    manifest = folder / "recent-exits.json"
    if manifest.exists():
        recent = exit_check(folder, rows[begin + 9:begin + 13], "recent", read(manifest)["sha256"])
    gates["stable_exits_retained"] = 0 < exits["stable"] == exits["retained"]
    gates["under_420_seconds"] = within_deadline(wall, summary["duration_ms"])
    return dict(accepted=all(gates.values()), gates=gates, seconds=wall, exit_replay=exits,
                repeatability=repeatability(samples, len(inputs)), recent_exits=recent,
                stages_ms={s["name"]: s["duration_ms"] for s in summary["stages"]},
                counts=counts, regions=sorted(set(all_pass.values()) - {"?"}),
                peak_mib=paired[0]["peakMiB"], fixed=len(inputs),
                order="ABBA", passed=list(map(len, samples)),
                stable=len(samples[0].keys() & samples[-1].keys()),
                retained=len((samples[0].keys() & samples[-1].keys())
                             & (samples[1].keys() | samples[2].keys())),
                fixed_regions=[sorted(set(sample.values()) - {"?"}) for sample in samples],
                verify_s=[r["seconds"] for r in paired[1:]],
                binaries=manifest_data["programs"])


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
