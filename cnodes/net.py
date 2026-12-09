# -*- coding: utf-8 -*-
"""网络与 Clash 控制面：TUN 开关、控制探测、TCP 探测、HTTP 抓取。"""
from __future__ import annotations

import json
import socket
import time
import urllib.request

from .util import log
from .config import Config

DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))
UA = "clash-eval/1.0"


def proxy_opener(proxy: str) -> urllib.request.OpenerDirector:
    return urllib.request.build_opener(
        urllib.request.ProxyHandler({"http": proxy, "https": proxy}))


def api(cfg: Config, path: str, method: str = "GET", body: dict | None = None,
        timeout: float = 20) -> str:
    url = cfg.get("clash.controller", "http://127.0.0.1:9097").rstrip("/") + path
    req = urllib.request.Request(url, method=method)
    req.add_header("Authorization", "Bearer " + str(cfg.get("clash.secret", "")))
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    with DIRECT.open(req, data=data, timeout=timeout) as resp:
        return resp.read().decode()


def tun_state(cfg: Config) -> bool | None:
    try:
        j = json.loads(api(cfg, "/configs", timeout=5))
        return bool((j.get("tun") or {}).get("enable"))
    except Exception:
        return None


def set_tun(cfg: Config, enable: bool) -> bool:
    api(cfg, "/configs", "PATCH", {"tun": {"enable": bool(enable)}}, timeout=10)
    return bool(enable)


def restore_tun(cfg: Config, state: bool | None) -> None:
    if state is None:
        return
    try:
        set_tun(cfg, state)
        log(f"TUN 已恢复为 {'开' if state else '关'}")
    except Exception as e:
        log(f"!! TUN 恢复失败（请手动检查）：{e}")


def control_probe(target: str = "1.2.3.4:443", timeout: float = 2.5) -> float:
    host, port = target.rsplit(":", 1)
    t = time.perf_counter()
    s = socket.socket()
    s.settimeout(timeout)
    try:
        s.connect((host, int(port)))
    except Exception:
        pass
    finally:
        s.close()
    return (time.perf_counter() - t) * 1000


def tcp_probe(node: dict, timeout: float = 2.2) -> tuple[dict, str, int | None] | None:
    host, port = str(node["server"]), int(node["port"])
    try:
        ip = socket.getaddrinfo(host, port, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
    except Exception:
        return None
    best = None
    for _ in range(2):
        s = socket.socket()
        s.settimeout(timeout)
        t = time.perf_counter()
        try:
            s.connect((ip, port))
            ms = int((time.perf_counter() - t) * 1000)
            best = ms if best is None else min(best, ms)
        except Exception:
            pass
        finally:
            s.close()
    return (node, ip, best) if best is not None else None


def fetch(url: str, cfg: Config, timeout: int | None = None) -> bytes:
    """抓取 URL：优先走本机代理，失败后直连。"""
    timeout = timeout or int(cfg.get("fetch.timeout", 30))
    proxy = cfg.get("network.proxy")
    order = [proxy, None] if cfg.get("network.fetch_proxy_first", True) and proxy else [None, proxy]
    errors = []
    for px in order:
        opener = proxy_opener(px) if px else DIRECT
        req = urllib.request.Request(url, headers={"User-Agent": UA, "Accept": "*/*"})
        try:
            with opener.open(req, timeout=timeout) as resp:
                return resp.read()
        except Exception as e:
            errors.append(f"{'proxy' if px else 'direct'}:{type(e).__name__}")
    raise RuntimeError(" / ".join(errors))
