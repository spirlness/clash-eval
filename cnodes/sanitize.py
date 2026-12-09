# -*- coding: utf-8 -*-
"""节点清洗：把订阅里的脏字段修正成 mihomo 内核能接受的形式。"""
from __future__ import annotations

import base64
import re

UUID_RE = re.compile(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
NET_OK = {"tcp", "ws", "grpc", "http", "h2"}
SHORT_ID_RE = re.compile(r"(?:[0-9a-f]{2}){0,8}")


def clean_node(node: dict) -> dict | None:
    """返回清洗后的副本；无法修复则返回 None。"""
    p = {k: v for k, v in node.items() if not k.startswith("_")}
    p.pop("dialer-proxy", None)
    t = p.get("type")
    if t == "vless":
        if not UUID_RE.match(str(p.get("uuid", ""))):
            return None
        if p.get("flow") and p["flow"] != "xtls-rprx-vision":
            p.pop("flow", None)
        ro = p.get("reality-opts")
        if ro:
            pk = str(ro.get("public-key") or "").strip()
            try:
                raw = base64.urlsafe_b64decode(pk + "=" * (-len(pk) % 4))
            except Exception:
                raw = b""
            if len(raw) != 32:
                return None
            sid = str(ro.get("short-id") or "").strip().lower()
            ro["short-id"] = sid if SHORT_ID_RE.fullmatch(sid) else ""
            ro["public-key"] = pk
        if p.get("network", "tcp") not in NET_OK:
            return None
    elif t == "vmess":
        if not UUID_RE.match(str(p.get("uuid", ""))):
            return None
        if p.get("network", "tcp") not in NET_OK:
            return None
        try:
            p["alterId"] = int(p.get("alterId", 0) or 0)
        except Exception:
            p["alterId"] = 0
        if not p.get("cipher"):
            p["cipher"] = "auto"
    elif t == "trojan":
        if not p.get("password"):
            return None
        if p.get("network", "tcp") not in NET_OK:
            return None
    elif t == "ss":
        if not p.get("password") or not p.get("cipher"):
            return None
    elif t == "hysteria2":
        if not p.get("password"):
            return None
        if p.get("obfs") and not p.get("obfs-password"):
            p.pop("obfs", None)
            p.pop("obfs-password", None)
    elif t == "tuic":
        if not UUID_RE.match(str(p.get("uuid", ""))) or not p.get("password"):
            return None
    else:
        return None
    return p
