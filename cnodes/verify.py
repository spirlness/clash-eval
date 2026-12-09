# -*- coding: utf-8 -*-
"""真实流量验证：只有 gstatic/google/cloudflare 都通过才算可用。

免费节点里大量「延迟正常但一用就断」的假节点，握手测速无法识别，
所以下发前必须过一次真实 HTTPS 请求。
"""
from __future__ import annotations

import time
import urllib.request

from . import net
from .util import log
from .config import Config
from .core import TempCore
from .state import Run
from .util import endpoint_key, read_json, strip_meta, write_json

UDP_TYPES = {"hysteria2", "tuic"}
CHECKS = (
    ("gstatic", "https://www.gstatic.com/generate_204"),
    ("google", "https://www.google.com/generate_204"),
    ("cf", "https://www.cloudflare.com/cdn-cgi/trace"),
    ("github", "https://api.github.com/zen"),
)


def select(cfg: Config, scan: list[dict], limit: int = 0) -> list[dict]:
    want = set(cfg.get("pc.regions", [])) | set(cfg.get("phone.regions", [])) | set(
        cfg.get("phone.extra_regions", []))
    max_ms = int(cfg.get("verify.max_ms", 4000))
    sel, seen = [], set()

    def add(p: dict) -> None:
        ep = endpoint_key(p)
        if ep in seen:
            return
        seen.add(ep)
        sel.append(p)

    for p in scan:
        if p.get("_exit") in want and p.get("_best", 99999) <= max_ms:
            add(p)
    for p in scan:
        if p.get("type") in UDP_TYPES:
            add(p)
    for p in sorted(scan, key=lambda x: x.get("_best", 99999))[: int(cfg.get("verify.top_extra", 14))]:
        add(p)
    if limit:
        sel = sel[:limit]
    return sel


def run(cfg: Config, run_dir: Run, args) -> list[dict]:
    scan = read_json(run_dir.file("scan.json"), None)
    if scan is None:
        raise SystemExit(f"{run_dir.name} 缺少 scan.json，请先运行 `python -m cnodes scan`")
    sel = select(cfg, scan, int(getattr(args, "limit", 0) or 0))
    log(f"验证样本 {len(sel)}")

    work = []
    origin: dict[str, dict] = {}
    for p in sel:
        q = strip_meta(p)
        q["name"] = str(p.get("name") or f"v{len(work):03d}")
        origin[q["name"]] = p
        work.append(q)

    prev_tun = net.tun_state(cfg)
    if prev_tun is None:
        raise SystemExit("Clash 控制器不可达，无法关闭 TUN")
    core: TempCore | None = None
    try:
        net.set_tun(cfg, False)
        time.sleep(1.5)
        cp = net.control_probe(str(cfg.get("network.control_target")), 2.5)
        log(f"控制探测 {cp:.0f}ms")
        if cp < float(cfg.get("network.control_min_ms", 1500)):
            raise SystemExit("TUN 仍在拦截流量（控制探测过快），已中止")

        core = TempCore.ready(cfg, work, "verify", run_dir.path, run_dir.log_path("temp-core"))
        if core.dropped:
            log(f"内核剔除 {len(core.dropped)} 条")
        alive = {p["name"] for p in core.nodes}

        px = urllib.request.build_opener(urllib.request.ProxyHandler({
            "http": f"http://127.0.0.1:{int(cfg.get('temp_core.mixed_port', 7893))}",
            "https": f"http://127.0.0.1:{int(cfg.get('temp_core.mixed_port', 7893))}",
        }))
        require = cfg.get("verify.require", {})
        for name, p in origin.items():
            if name not in alive:
                p["_https_ok"] = False
                p["_https"] = {"error": "core-rejected"}
                continue
            core.api("/proxies/GLOBAL", "PUT", {"name": name})
            time.sleep(0.3)
            res = {}
            for key, url in CHECKS:
                try:
                    t = time.time()
                    r = px.open(url, timeout=12)
                    r.read(64)
                    res[key] = [r.status, int((time.time() - t) * 1000)]
                except Exception as e:
                    res[key] = [0, type(e).__name__]
                time.sleep(0.12)
            good = all(res.get(k, [0])[0] == v for k, v in require.items())
            p["_https_ok"] = bool(good)
            p["_https"] = res
            log(f"  {'OK ' if good else 'BAD'} {p.get('_best', 0):>5}ms {p['type']:<9} "
                f"{p['server']}:{p['port']} exit={p.get('_exit')} "
                f"g={res['gstatic'][0]} go={res['google'][0]} cf={res['cf'][0]} gh={res['github'][0]}")

        write_json(run_dir.file("verified.json"), sel)
        ok = sum(1 for p in sel if p.get("_https_ok"))
        log(f"真实流量通过 {ok}/{len(sel)}")
        return sel
    finally:
        if core:
            core.close()
            time.sleep(0.4)
        net.restore_tun(cfg, prev_tun)
