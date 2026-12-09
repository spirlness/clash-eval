# -*- coding: utf-8 -*-
"""一屏状态：运行目录、订阅、Clash 控制面、手机端服务。"""
from __future__ import annotations

import json
import socket
from pathlib import Path

import yaml

from . import net
from .util import log
from .build_phone import lan_ip, sub_url
from .config import Config
from .state import list_runs
from .util import read_json


def _port_open(port: int, host: str = "127.0.0.1") -> bool:
    s = socket.socket()
    s.settimeout(1.2)
    try:
        s.connect((host, port))
        return True
    except Exception:
        return False
    finally:
        s.close()


def run(cfg: Config, args=None) -> None:
    log("== 运行目录 ==")
    runs = list_runs(cfg)
    if not runs:
        log("  （空）")
    for r in runs[:5]:
        parts = []
        stats = read_json(r.file("pool-stats.json"), {}) or {}
        if stats.get("union"):
            parts.append(f"池{stats['union']}")
        for fn, key in (("scan.json", "扫描"), ("verified.json", "验证")):
            data = read_json(r.file(fn), None)
            if isinstance(data, list):
                parts.append(f"{key}{len(data)}")
        log(f"  {r.name:<18} {' '.join(parts) or '（仅源）'}")
    if runs:
        stats = read_json(runs[0].file("pool-stats.json"), {}) or {}
        if stats:
            log(f"  最近新增 {stats.get('new')}，合并池 {stats.get('union')}")

    log("== 电脑订阅 ==")
    sub_path = Path(cfg.get("clash.subscription"))
    try:
        sub = yaml.safe_load(sub_path.read_text(encoding="utf-8"))
        proxies = sub.get("proxies") or []
        log(f"  {sub_path}")
        log(f"  节点 {len(proxies)}，分组 " + ", ".join(
            f"{g['name']}({len(g.get('proxies') or [])})" for g in sub.get("proxy-groups") or []))
    except Exception as e:
        log(f"  读取失败：{e}")

    log("== Clash 控制面 ==")
    try:
        conf = json.loads(net.api(cfg, "/configs", timeout=4))
        log(f"  mode={conf.get('mode')}  tun={(conf.get('tun') or {}).get('enable')}")
        try:
            now = json.loads(net.api(cfg, "/proxies/GLOBAL", timeout=4)).get("now")
            log(f"  GLOBAL={now}")
        except Exception:
            pass
    except Exception as e:
        log(f"  不可达：{type(e).__name__}")

    log("== 手机端 ==")
    out = cfg.path("paths.output")
    pngs = sorted(p.name for p in out.glob("*.png")) if out.exists() else []
    log(f"  {out}（{len(pngs)} 张二维码）")
    log(f"  订阅 {sub_url(cfg)}")
    log(f"  局域网 IP {lan_ip(cfg)}")
    port = int(cfg.get("phone.port", 59192))
    log(f"  端口 {port}：{'监听中' if _port_open(port) else '未监听'}")
