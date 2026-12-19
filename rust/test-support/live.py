"""Explicit Windows Live suite. Never use the workstation controller for publication."""

import argparse
import copy
import datetime as dt
import hashlib
import http.client
import http.server
import json
import os
import random
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from pathlib import Path
from urllib.parse import urlsplit

try:
    import psutil
    _PSUTIL_ERR = (psutil.Error,)
except ImportError:
    psutil = None
    _PSUTIL_ERR = ()

try:
    import yaml
    _YAML_ERR = (yaml.YAMLError,)
except ImportError:
    yaml = None
    _YAML_ERR = ()

from live_gate import EXIT_DIGEST, SITES, evaluate, identity, read, require

ROOT = Path(__file__).resolve().parents[2]
HISTORY = ROOT / "data/compare/live-gate-20261213/burst"
BASELINE_HASH = "2d8d000ba7c8d0f936ba4ecbd1d8610202a985322e9553921e6040ab0f7c3547"


def sha(path):
    with path.open("rb") as f:
        digest = hashlib.sha256()
        for chunk in iter(lambda: f.read(65536), b""):
            digest.update(chunk)
        return digest.hexdigest()


def verify_baseline(baseline, expected_hash=None):
    expected = (
        BASELINE_HASH if expected_hash is None else expected_hash.strip().lower()
    )
    require(
        len(expected) == 64 and all(c in "0123456789abcdef" for c in expected),
        "invalid baseline hash",
    )
    require(sha(baseline) == expected, "expected pinned dual-core baseline")
    return expected


def save(path, obj):
    path.write_text(json.dumps(obj, ensure_ascii=False, indent=2), encoding="utf8")


def request(port, token, method, path, body=b""):
    con = http.client.HTTPConnection("127.0.0.1", port, timeout=45)
    try:
        con.request(
            method,
            path,
            body,
            {"Authorization": "Bearer " + token, "Content-Type": "application/json"},
        )
        response = con.getresponse()
        return response.status, response.read()
    finally:
        con.close()


class Workstation:
    def __init__(self, cfg):
        clash = cfg["clash"]
        url = urlsplit(clash["controller"])
        require(
            url.scheme == "http" and url.hostname == "127.0.0.1" and url.port,
            "expected loopback controller",
        )
        self.port = url.port
        self.secret = clash["secret"]
        self.files = [
            Path(os.path.expandvars(clash[k]))
            for k in ("subscription", "profile", "runtime")
        ]
        paths = cfg["paths"]
        self.files.append(Path(paths["output"]) / ".cnodes-current")
        self.data = Path(paths["data"])
        self.before = self.state()

    def get(self, path):
        status, body = request(self.port, self.secret, "GET", path)
        require(status == 200, "controller unavailable")
        return json.loads(body)

    def tun(self):
        on = self.get("/configs")["tun"]["enable"]
        require(type(on) is bool, "invalid TUN state")
        return on

    def set_tun(self, on):
        require(type(on) is bool, "invalid TUN change")
        status, _ = request(
            self.port,
            self.secret,
            "PATCH",
            "/configs",
            json.dumps({"tun": {"enable": on}}).encode(),
        )
        require(200 <= status < 300 and self.tun() == on, "TUN readback failed")

    def state(self):
        require(
            not (self.data / "tun-recovery.json").exists(),
            "workstation recovery pending",
        )
        return (
            self.tun(),
            self.get("/configs")["mode"],
            self.get("/proxies/GLOBAL")["now"],
            *[sha(p) for p in self.files],
        )


@contextmanager
def sandbox(trial, cfg, station, exe, db):
    if psutil is None:
        raise RuntimeError("psutil is required for sandbox")
    home = trial / "target"
    home.mkdir()
    shutil.copyfile(db, home / "Country.mmdb")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    require(port != station.port, "controller collision")
    token = secrets.token_hex(32)
    runtime = {
        "external-controller": f"127.0.0.1:{port}",
        "secret": token,
        "allow-lan": False,
        "tun": {"enable": False},
        "mode": "global",
        "log-level": "warning",
        "rules": ["MATCH,DIRECT"],
    }
    save(home / "config.yaml", runtime)
    save(trial / "runtime.yaml", runtime)
    with (trial / "target.log").open("wb") as log:
        target = subprocess.Popen(
            [exe, "-d", home, "-f", home / "config.yaml"],
            stdout=log,
            stderr=log,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        try:
            proc = psutil.Process(target.pid)
            for _ in range(60):
                require(target.poll() is None, "sandbox exited")
                if any(
                    c.laddr.port == port and c.status == "LISTEN"
                    for c in proc.net_connections("tcp")
                ):
                    break
                time.sleep(0.2)
            else:
                raise ValueError("sandbox not ready")
            status, body = request(port, token, "GET", "/configs")
            require(
                status == 200 and json.loads(body)["tun"]["enable"] is False,
                "sandbox TUN must be off",
            )
            journal = trial / "tun-recovery.json"
            original = station.before[0]

            class Router(http.server.BaseHTTPRequestHandler):
                def log_message(self, *args):
                    pass

                def handle_command(self):
                    if self.headers.get("Authorization") != "Bearer " + token:
                        return self.send_error(401)
                    data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
                    # The only mutation on the workstation is a bounded TUN off/restore pair.
                    if (
                        self.path == "/configs"
                        and self.command == "GET"
                        and (journal.exists() or not self.server.publishing)
                    ):
                        reply = json.dumps({"tun": {"enable": station.tun()}}).encode()
                        status = 200
                    elif (
                        self.path == "/configs"
                        and self.command == "PATCH"
                        and journal.exists()
                    ):
                        with self.server.guard:
                            expected = self.server.sequence
                            if not expected or json.loads(data) != {
                                "tun": {"enable": expected[0]}
                            }:
                                return self.send_error(403)
                            station.set_tun(expected.pop(0))
                            self.server.publishing = (
                                not expected and self.server.maintenance
                            )
                        status, reply = 204, b""
                    elif (
                        self.server.publishing
                        and target.poll() is None
                        and not journal.exists()
                    ):
                        status, reply = request(
                            port, token, self.command, self.path, data
                        )
                    else:
                        return self.send_error(403)
                    self.send_response(status)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(reply)))
                    self.end_headers()
                    self.wfile.write(reply)

                do_GET = do_PATCH = do_PUT = handle_command

            with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Router) as svr:
                svr.guard = threading.Lock()
                svr.publishing = False
                svr.sequence = []
                svr.maintenance = False
                cfg["clash"].update(
                    controller=f"http://127.0.0.1:{svr.server_port}",
                    secret=token,
                    tun=False,
                    exe=str(exe),
                )
                save(trial / "settings.json", cfg)
                thread = threading.Thread(target=svr.serve_forever, daemon=True)
                thread.start()
                try:
                    yield svr, target
                    require(target.poll() is None, "sandbox exited early")
                    code, body = request(port, token, "GET", "/configs")
                    require(
                        code == 200 and json.loads(body)["tun"]["enable"] is False,
                        "test core changed TUN",
                    )
                finally:
                    svr.shutdown()
                    thread.join()
                    with svr.guard:
                        if station.tun() != original:
                            station.set_tun(original)
        finally:
            if target.poll() is None:
                target.terminate()
            target.wait(timeout=10)


def detect_fallback(stage, folder, log_text):
    if stage == "scan":
        files = [folder / "scan-metrics.json"]
    elif stage == "verify":
        files = [folder / "verify-metrics.json"]
    else:
        files = [
            folder / "runs/live/scan-metrics.json",
            folder / "runs/live/verify-metrics.json",
        ]
    fallback = False
    missing_structured = False
    for path in files:
        if not path.is_file():
            missing_structured = True
            continue
        metrics = read(path)
        if any(metrics.get(key, 0) > 0 for key in ("switch_failures", "init_failures", "handshake_fallbacks")):
            fallback = True
        if "init_failures" not in metrics:
            missing_structured = True
    if fallback:
        return True
    for log_dir in (folder / "logs", folder / "runs/live/logs"):
        if not log_dir.is_dir():
            continue
        for path in log_dir.glob("temp-core*.log"):
            try:
                if "Start Mixed(http+socks) server error" in path.read_text(
                    encoding="utf8", errors="replace"
                ):
                    return True
            except OSError:
                return True
    if missing_structured:
        return any(label in log_text for label in ("降级", "交由主内核"))
    return False


def select_fixed_sample(results, limit=30, seed=20261213):
    items = [
        {k: v for k, v in n.items() if not k.startswith("_https")} for n in results
    ]
    random.Random(seed).shuffle(items)
    reps = {}
    for node in items:
        reps.setdefault(node.get("_exit"), node)
    sample = list(reps.values())[:limit]
    if len(sample) < limit:
        chosen = {id(n) for n in sample}
        sample.extend([n for n in items if id(n) not in chosen][: limit - len(sample)])
    require(len(sample) == limit, "insufficient fixed sample")
    return sample


def recent_sample(previous, current, limit=21):
    """Freeze only configurations with an observed exit in both runs."""
    def eligible(node):
        cc = node.get("_exit")
        return (node.get("_https_ok") is True and isinstance(cc, str)
                and len(cc) == 2 and cc.isascii() and cc.isalpha() and cc.isupper())

    seen = {identity(node) for node in previous if eligible(node)}
    recent = {identity(node): node for node in current if eligible(node) and identity(node) in seen}
    return [{k: v for k, v in recent[key].items() if not k.startswith("_")}
            for key in sorted(recent)[:limit]]


def execute(trial, station, router, target, programs, slot, side, stage, folder):
    require(
        station.state() == station.before and target.poll() is None,
        "state changed before " + slot,
    )
    binary, digest = programs[side]
    require(sha(binary) == digest, "binary changed")
    router.maintenance = stage == "maintain"
    router.publishing = False
    router.sequence = [False, station.before[0]]
    cmd = [
        binary,
        "--config",
        trial / "settings.json",
        stage,
        "--run",
        "live" if router.maintenance else folder,
    ]
    if router.maintenance:
        cmd += ["--sources", trial / "sources.txt", "--throughput", "--apply"]
    elif stage == "scan":
        cmd += ["--all", "--no-sub"]
    env = {k: v for k, v in os.environ.items() if not k.startswith("CNODES_")}
    print("Live", slot, stage, "started", flush=True)
    logfile = folder / (stage + ".log")
    peak = 0
    with logfile.open("wb") as log:
        start = time.monotonic()
        child = subprocess.Popen(cmd, stdout=log, stderr=log, env=env)
        try:
            process = psutil.Process(child.pid)
            while child.poll() is None:
                try:
                    tree = [
                        process,
                        *process.children(recursive=True),
                        psutil.Process(target.pid),
                    ]
                    peak = max(peak, sum(p.memory_info().rss for p in tree))
                except psutil.Error:
                    pass
                try:
                    child.wait(timeout=0.2)
                except subprocess.TimeoutExpired:
                    pass
        finally:
            if child.poll() is None:
                try:
                    child.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    child.terminate()
                    child.wait()
        seconds = round(time.monotonic() - start, 3)
    text = logfile.read_text(encoding="utf8", errors="replace")
    ok = (
        station.state() == station.before
        and not router.sequence
        and not (trial / "tun-recovery.json").exists()
    )
    row = {
        "slot": slot,
        "side": side,
        "stage": stage,
        "seconds": seconds,
        "rc": child.returncode,
        "unchanged": ok,
        "peakMiB": round(peak / 1048576, 2),
        "fallback": detect_fallback(stage, folder, text),
        "binary": digest,
    }
    require(
        ok and child.returncode == 0 and target.poll() is None,
        "execution or recovery failed: " + slot,
    )
    if not router.maintenance:
        nodes = read(folder / ("verified.json" if stage == "verify" else "scan.json"))
        row.update(
            count=len(nodes), passed=sum(n.get("_https_ok") is True for n in nodes)
        )
    with (trial.parent / "metrics.jsonl").open("a", encoding="utf8") as stream:
        stream.write(json.dumps(row) + "\n")
    print("Live", slot, seconds, "s", flush=True)


def main():
    if psutil is None or yaml is None:
        raise RuntimeError("psutil and PyYAML are required for live suite")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, default=Path("config/settings.yaml"))
    parser.add_argument("--baseline", type=Path, default=HISTORY / "previous.exe")
    parser.add_argument("--baseline-hash", default=None)
    parser.add_argument(
        "--exit-fixture", type=Path, default=ROOT / "data/compare/exit-fixtures/20261219/pool.json"
    )
    parser.add_argument("--candidate-hash", required=True)
    parser.add_argument("--sources", type=Path, default=ROOT / "config/sources.txt")
    parser.add_argument("--expected-sources", type=int, default=None)
    parser.add_argument("--preflight", action="store_true")
    args = parser.parse_args()
    os.chdir(ROOT)
    exe = Path(
        os.environ.get(
            "CNODES_TEST_MIHOMO", r"C:\Program Files\Clash Verge\verge-mihomo.exe"
        )
    ).resolve()
    db = Path(
        os.environ.get("CNODES_TEST_COUNTRY_MMDB", "coretest/Country.mmdb")
    ).resolve()
    candidate = ROOT / "rust/target/candidate/release/cnodes.exe"
    baseline = args.baseline.resolve()
    sources = args.sources.resolve()
    cfg = copy.deepcopy(yaml.safe_load(args.config.read_bytes()))
    require(not cfg.get("fetch", {}).get("backoff", False), "Live requires all sources")
    require(
        cfg.get("network", {}).get("control_min_ms", 1500) >= 1500,
        "unsafe control threshold",
    )
    require(
        cfg["verify"]["require"] == SITES
        and cfg["scan"].get("max_profiles", 6144) == 6144,
        "unexpected validation settings",
    )
    source_count = len(
        [
            s
            for s in sources.read_text(encoding="utf-8-sig").splitlines()
            if s.strip() and not s.lstrip().startswith("#")
        ]
    )
    if args.expected_sources is not None:
        require(
            source_count == args.expected_sources,
            f"expected {args.expected_sources} sources, got {source_count}",
        )
    else:
        require(source_count >= 1, "expected at least 1 source")
    require(exe.is_file() and db.is_file(), "missing mihomo or database")
    require(sha(candidate) == args.candidate_hash.lower(), "wrong candidate")
    verify_baseline(baseline, args.baseline_hash)
    require(sha(args.exit_fixture) == EXIT_DIGEST, "expected pinned 21-node input")
    station = Workstation(cfg)
    require(
        subprocess.run(
            [candidate, "--config", args.config, "doctor"],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ).returncode
        == 0,
        "doctor failed",
    )
    base = station.data / "pools/base.json"
    require(base.is_file(), "missing base pool")
    seed = max(
        (station.data / "runs").glob("*/verified.json"), key=lambda p: p.stat().st_mtime
    )
    if args.preflight:
        print("Live preflight passed")
        return 0
    parent = ROOT / "data/compare"
    parent.mkdir(parents=True, exist_ok=True)
    root = Path(
        tempfile.mkdtemp(
            prefix="live-"
            + dt.datetime.now(dt.timezone.utc).strftime("%Y%m%d-%H%M%S-"),
            dir=parent,
        )
    )
    trial = root / "trial"
    trial.mkdir()
    print("Private evidence:", trial.relative_to(ROOT), flush=True)
    programs = {"A": (baseline, sha(baseline)), "B": (candidate, sha(candidate))}
    save(root / "baseline.json", {"programs": {k: v[1] for k, v in programs.items()},
                                  "exit_fixture_sha256": EXIT_DIGEST})
    for name in ["pools", "runs/seed", "coretest"]:
        (trial / name).mkdir(parents=True)
    shutil.copyfile(base, trial / "pools/base.json")
    shutil.copy2(seed, trial / "runs/seed/verified.json")
    shutil.copyfile(db, trial / "coretest/Country.mmdb")
    shutil.copyfile(station.files[0], trial / "subscription.yaml")
    shutil.copyfile(sources, trial / "sources.txt")
    cfg["paths"].update(
        {
            k: str(trial / v)
            for k, v in {
                "data": ".",
                "backup": "backups",
                "output": "phone",
                "coretest": "coretest",
            }.items()
        }
    )
    cfg["clash"].update(
        {k: str(trial / (k + ".yaml")) for k in ("subscription", "profile", "runtime")}
    )
    with sandbox(trial, cfg, station, exe, db) as (router, target):

        def run(slot, side, stage, folder):
            execute(trial, station, router, target, programs, slot, side, stage, folder)

        run("trial", "B", "maintain", trial)
        results = read(trial / "runs/live/verified.json")
        sample = select_fixed_sample(results)
        recent = recent_sample(read(trial / "runs/seed/verified.json"), results)
        batches = [("verify", "q"), ("scan", "missing")]
        if recent:
            frozen = trial / "recent-pool.json"
            save(frozen, recent)
            save(trial / "recent-exits.json", {"sha256": sha(frozen)})
            batches.append(("scan", "recent"))
        for stage, prefix in batches:
            for i, side in enumerate("ABBA", 1):
                slot = f"{prefix}{i}{side}"
                folder = trial / slot
                folder.mkdir()
                if stage == "verify":
                    save(folder / "scan.json", sample)
                else:
                    shutil.copyfile(args.exit_fixture if prefix == "missing" else frozen, folder / "pool.json")
                run(slot, side, stage, folder)
    require(station.state() == station.before, "final state changed")
    report = evaluate(trial)
    report["controller_restored"] = True
    report["mihomo_sha256"] = sha(exe)
    report["country_db_sha256"] = sha(db)
    report.update(
        evidence=str(trial.relative_to(ROOT)),
        scan=read(trial / "runs/live/scan-metrics.json"),
        verification=read(trial / "runs/live/verify-metrics.json"),
    )
    save(root / "result.json", report)
    save(ROOT / "rust/target/live-result.json", report)
    print(json.dumps(report["gates"]))
    return 0 if report["accepted"] else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (
        OSError,
        ValueError,
        KeyError,
        TypeError,
        RuntimeError,
        IndexError,
        StopIteration,
        KeyboardInterrupt,
        *_PSUTIL_ERR,
        *_YAML_ERR,
        http.client.HTTPException,
    ) as error:
        # Never include arbitrary controller responses, credentials or node records.
        print(
            "Live stopped:",
            type(error).__name__,
            str(error)
            if type(error) is ValueError and len(str(error)) < 90
            else "inspect private logs",
            file=sys.stderr,
        )
        sys.exit(2)
