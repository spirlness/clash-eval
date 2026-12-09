# -*- coding: utf-8 -*-
"""服务器侧地理标注：域名解析 + ip-api 批量查询。

用于「按服务器所在国筛节点」（例如只扫香港），避免逐条连接测出口。
"""
from __future__ import annotations

import collections
import ipaddress
import json
import re
import socket
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from .util import log
from .config import Config
from .net import DIRECT
from .state import Run
from .util import read_json, write_json

IPV4_RE = re.compile(r"^\d+\.\d+\.\d+\.\d+$")


def _is_ip(s: str) -> bool:
    try:
        ipaddress.ip_address(s)
        return True
    except Exception:
        return False


def resolve_domains(domains: list[str], cache_path: Path, workers: int = 300) -> dict:
    cache = read_json(cache_path, {}) or {}
    todo = [d for d in domains if d not in cache]
    log(f"域名解析：共 {len(domains)}，待解析 {len(todo)}")

    def one(d: str):
        try:
            return d, socket.getaddrinfo(d, 443, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
        except Exception:
            return d, None

    if todo:
        with ThreadPoolExecutor(max_workers=workers) as ex:
            for d, ip in ex.map(one, todo):
                cache[d] = ip
        write_json(cache_path, cache)
    return cache


def batch_country(ips: list[str], cache_path: Path) -> dict:
    cache = read_json(cache_path, {}) or {}
    todo = [ip for ip in ips if ip not in cache]
    log(f"IP 国别查询：共 {len(ips)}，待查 {len(todo)}")
    for i in range(0, len(todo), 100):
        chunk = todo[i:i + 100]
        req = urllib.request.Request(
            "http://ip-api.com/batch?fields=status,countryCode,query",
            data=json.dumps(chunk).encode(),
            headers={"Content-Type": "application/json"},
        )
        try:
            with DIRECT.open(req, timeout=30) as resp:
                rows = json.loads(resp.read())
            for row in rows:
                cache[row.get("query")] = row.get("countryCode")
        except Exception as e:
            log(f"  批次 {i // 100 + 1} 失败：{type(e).__name__}")
        write_json(cache_path, cache)
        log(f"  已查 {min(i + 100, len(todo))}/{len(todo)}")
        if i + 100 < len(todo):
            time.sleep(4.2)
    return cache


def run(cfg: Config, run_dir: Run, args) -> dict:
    pool_path = run_dir.file("pool.json")
    pool = read_json(pool_path, None)
    if pool is None:
        raise SystemExit(f"{run_dir.name} 缺少 pool.json，请先运行 `python -m cnodes pool`")

    servers = {str(p.get("server", "")) for p in pool if p.get("server")}
    domains = sorted(s for s in servers if not _is_ip(s))
    dns = resolve_domains(domains, run_dir.file("dns-cache.json"))
    ips = {s for s in servers if _is_ip(s)} | {ip for ip in dns.values() if ip}
    geo = batch_country(sorted(ips), run_dir.file("ip-geo.json"))

    for p in pool:
        srv = str(p.get("server", ""))
        ip = srv if _is_ip(srv) else dns.get(srv)
        p["_srv_cc"] = geo.get(ip) if ip else None
    write_json(run_dir.file("pool-geo.json"), pool)

    dist = collections.Counter(p.get("_srv_cc") or "?" for p in pool)
    log("服务器国别分布：" + ", ".join(f"{k}:{v}" for k, v in dist.most_common(12)))
    country = (getattr(args, "country", None) or "").upper()
    if country:
        hits = sum(1 for p in pool if p.get("_srv_cc") == country)
        log(f"{country} 候选：{hits}")
    return {"geo": dict(dist), "country": country}
