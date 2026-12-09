# -*- coding: utf-8 -*-
"""直连扫描：TCP 可达性 → 临时内核握手 → 复测延迟 → 真实出口。"""
from __future__ import annotations

import collections
import json
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor

from . import net
from .util import log
from .config import Config
from .core import TempCore
from .parsing import is_valid
from .sanitize import clean_node
from .state import Run
from .util import endpoint_key, read_json, write_json

UDP_TYPES = {"hysteria2", "tuic"}


def _load_pool(run: Run) -> list[dict]:
    geo = run.file("pool-geo.json")
    return read_json(geo if geo.exists() else run.file("pool.json"), []) or []


def build_candidates(cfg: Config, run: Run, args) -> list[dict]:
    pool = _load_pool(run)
    new = read_json(run.file("new.json"), None)
    sub_nodes: list[dict] = []
    if not args.no_sub:
        import yaml
        sub = yaml.safe_load(open(cfg.require("clash.subscription"), encoding="utf-8"))
        sub_nodes = sub.get("proxies") or []

    country = (getattr(args, "country", None) or "").upper()
    picked: list[dict] = []
    seen: set = set()

    def add(p: dict, why: str) -> None:
        if not isinstance(p, dict):
            return
        ep = endpoint_key(p)
        if ep in seen:
            return
        seen.add(ep)
        q = dict(p)
        q["_why"] = why
        picked.append(q)

    if country:
        for p in pool:
            if str(p.get("_srv_cc", "")).upper() == country:
                add(p, "geo")
        for p in sub_nodes:
            if str(p.get("_srv_cc", "")).upper() == country:
                add(p, "sub")
    else:
        source = new if new is not None else pool
        for p in source:
            add(p, "new" if new is not None else "pool")
        for p in pool:
            if p.get("type") in UDP_TYPES:
                add(p, "udp")
            elif p.get("reality-opts"):
                add(p, "reality")
        if getattr(args, "all", False):
            for p in pool:
                add(p, "pool")
        for p in sub_nodes:
            add(p, "sub")

    if country and not picked:
        raise SystemExit(f"池中没有 _srv_cc={country} 的节点，请先运行 `python -m cnodes geo --country {country}`")
    if getattr(args, "limit", 0):
        picked = picked[: int(args.limit)]
    return picked


def _load_tcp_cache(path) -> dict:
    raw = read_json(path, None)
    cache: dict = {}
    if isinstance(raw, dict):
        for k, v in raw.items():
            try:
                cache[k] = int(v.get("ms") if isinstance(v, dict) else v[3])
            except Exception:
                continue
    elif isinstance(raw, list):
        for row in raw:
            try:
                p, ip, ms = row
                if ms is not None:
                    cache[f"{str(p['server']).lower()}:{int(p['port'])}"] = int(ms)
            except Exception:
                continue
    return cache


def _save_tcp_cache(path, rows: list[dict]) -> None:
    out = {}
    for r in rows:
        out[f"{r['server'].lower()}:{r['port']}"] = {"ip": r["ip"], "ms": r["ms"]}
    write_json(path, out)


def run(cfg: Config, run_dir: Run, args) -> list[dict]:
    cands = build_candidates(cfg, run_dir, args)
    log(f"候选 {len(cands)} 条")
    cleaned: list[dict] = []
    for p in cands:
        q = clean_node(p)
        if not q or not is_valid(q, allow_insecure=True):
            continue
        q["_why"] = p.get("_why")
        q["_src"] = p.get("_src")
        q["_srv_cc"] = p.get("_srv_cc")
        cleaned.append(q)
    tcp_c = [p for p in cleaned if p["type"] not in UDP_TYPES]
    udp_c = [p for p in cleaned if p["type"] in UDP_TYPES]
    log(f"清洗后 TCP {len(tcp_c)} + UDP {len(udp_c)}")

    prev_tun = net.tun_state(cfg)
    if prev_tun is None:
        raise SystemExit("Clash 控制器不可达，无法确认/关闭 TUN；请先启动 Clash Verge")
    core: TempCore | None = None
    try:
        net.set_tun(cfg, False)
        time.sleep(1.5)
        cp = net.control_probe(str(cfg.get("network.control_target")), 2.5)
        log(f"控制探测 {cp:.0f}ms")
        if cp < float(cfg.get("network.control_min_ms", 1500)):
            raise SystemExit("TUN 仍在拦截流量（控制探测过快），已中止")

        cache_path = run_dir.file("tcp-cache.json")
        cache = _load_tcp_cache(cache_path)
        todo = [p for p in tcp_c if f"{str(p['server']).lower()}:{int(p['port'])}" not in cache]
        log(f"TCP 探测：缓存 {len(tcp_c) - len(todo)}，待测 {len(todo)}")
        t0 = time.time()
        with ThreadPoolExecutor(max_workers=int(cfg.get("scan.tcp_workers", 200))) as ex:
            fresh = [r for r in ex.map(lambda p: net.tcp_probe(p, float(cfg.get("scan.tcp_timeout", 2.2))), todo) if r]
        log(f"TCP 开放 {len(fresh)}/{len(todo)}，用时 {time.time() - t0:.0f}s")
        rows = []
        for p in tcp_c:
            key = f"{str(p['server']).lower()}:{int(p['port'])}"
            if key in cache:
                rows.append({"server": p["server"], "port": int(p["port"]), "ip": None,
                             "ms": cache[key], "node": p})
        for node, ip, ms in fresh:
            rows.append({"server": node["server"], "port": int(node["port"]), "ip": ip,
                         "ms": ms, "node": node})
        _save_tcp_cache(cache_path, [r for r in rows if r["ms"] is not None])
        rows.sort(key=lambda r: r["ms"])

        by_server, dedup = {}, []
        for r in rows:
            s = str(r["server"]).lower()
            if s in by_server:
                continue
            by_server[s] = r
            dedup.append(r)
        log(f"TCP 开放 {len(rows)}，按服务器去重 {len(dedup)}")

        nodes, meta = [], {}
        for r in dedup:
            p = dict(r["node"])
            p.pop("_why", None)
            p.pop("_src", None)
            p.pop("_srv_cc", None)
            p["name"] = f"m{len(nodes):04d}"
            nodes.append(p)
            meta[p["name"]] = (r["node"], r["ip"], r["ms"])
        for p in udp_c:
            q = dict(p)
            q.pop("_why", None)
            q.pop("_src", None)
            q.pop("_srv_cc", None)
            q["name"] = f"m{len(nodes):04d}"
            nodes.append(q)
            meta[q["name"]] = (p, None, None)
        log(f"握手样本 {len(nodes)}")
        if not nodes:
            log("没有可达候选，本次扫描为空")
            write_json(run_dir.file("scan.json"), [])
            return []

        core = TempCore.ready(cfg, nodes, "scan", run_dir.path, run_dir.log_path("temp-core"))
        if core.dropped:
            log(f"内核剔除 {len(core.dropped)} 条：" + ", ".join(core.dropped[:12]))
        nodes = core.nodes

        t0 = time.time()
        with ThreadPoolExecutor(max_workers=int(cfg.get("scan.handshake_workers", 80))) as ex:
            first = list(ex.map(lambda p: (p,) + core.delay(p["name"], 1, int(cfg.get("scan.delay_timeout", 6000))), nodes))
        surv = [(p, rs[0]) for p, rs, best in first if best > 0]
        log(f"第一轮握手通过 {len(surv)}/{len(nodes)}，用时 {time.time() - t0:.0f}s")

        rounds = int(cfg.get("scan.refine_rounds", 2))
        timeout = int(cfg.get("scan.delay_timeout", 6000))

        def refine(item):
            p, r1 = item
            rs2, _ = core.delay(p["name"], rounds, timeout)
            allr = [r1] + rs2
            good = [x for x in allr if isinstance(x, int) and x > 0]
            return p, allr, (min(good) if good else -1)

        with ThreadPoolExecutor(max_workers=int(cfg.get("scan.refine_workers", 24))) as ex:
            res = list(ex.map(refine, surv))

        ok: list[dict] = []
        for p, rs, best in sorted(res, key=lambda r: (r[2] <= 0, r[2])):
            if best <= 0:
                continue
            mp, ip, ms = meta.get(p["name"], ({}, None, None))
            q = dict(p)
            q["_rounds"] = rs
            q["_best"] = best
            q["_tcp_ms"] = ms
            q["_ip"] = ip
            q["_src"] = mp.get("_src")
            q["_why"] = mp.get("_why")
            q["_srv_cc"] = mp.get("_srv_cc")
            ok.append(q)
            log(f"  D {best:>5}ms {str(rs):<16} {p['type']:<9} {p['server']}:{p['port']} [{q['_why']}]")
        log(f"直连可用 {len(ok)}")

        px = urllib.request.build_opener(urllib.request.ProxyHandler({
            "http": f"http://127.0.0.1:{int(cfg.get('temp_core.mixed_port', 7893))}",
            "https": f"http://127.0.0.1:{int(cfg.get('temp_core.mixed_port', 7893))}",
        }))

        def cf_exit() -> tuple[str | None, str | None]:
            with px.open("https://www.cloudflare.com/cdn-cgi/trace", timeout=10) as resp:
                data = {}
                for line in resp.read().decode("utf-8", "ignore").splitlines():
                    if "=" in line:
                        k, v = line.split("=", 1)
                        data[k] = v
                return data.get("loc"), data.get("ip")

        def ipapi_exit() -> dict:
            for attempt in range(2):
                try:
                    return json.loads(px.open(
                        "http://ip-api.com/json/?fields=countryCode,city,query,isp", timeout=8).read())
                except Exception:
                    time.sleep(3 + attempt * 3)
            raise RuntimeError("ip-api failed")

        for p in sorted(ok, key=lambda x: x["_best"]):
            try:
                core.api("/proxies/GLOBAL", "PUT", {"name": p["name"]})
                time.sleep(0.3)
                loc, ip = cf_exit()
                if loc:
                    p["_exit"] = loc
                    p["_exit_ip"] = ip
                    p["_isp"] = "cloudflare"
                else:
                    j = ipapi_exit()
                    p["_exit"] = j.get("countryCode")
                    p["_exit_city"] = j.get("city")
                    p["_exit_ip"] = j.get("query")
                    p["_isp"] = j.get("isp")
                log(f"  E {p['_best']:>5}ms {p['type']:<9} {p['server']}:{p['port']} -> "
                    f"{p['_exit']} {p.get('_exit_ip')}")
            except Exception as e:
                p["_exit"] = None
                log(f"  E {p['_best']:>5}ms {p['type']:<9} {p['server']}:{p['port']} -> 失败 {type(e).__name__}")
            time.sleep(0.15)

        write_json(run_dir.file("scan.json"), ok)
        log("出口分布：" + str(dict(collections.Counter(p.get("_exit") for p in ok))))
        log("按来源：" + str(dict(collections.Counter(p.get("_why") for p in ok))))
        return ok
    finally:
        if core:
            core.close()
            time.sleep(0.4)
        net.restore_tun(cfg, prev_tun)
