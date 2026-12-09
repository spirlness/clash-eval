# -*- coding: utf-8 -*-
"""统一解析：Clash YAML / base64 订阅 / 节点 URI → 统一节点 dict。

支持协议：vless（reality/ws/grpc/tcp）、vmess、trojan、ss、hysteria2、tuic。
输出字段与 mihomo 的 proxies 项一致，另加 `_src` 记录来源。
"""
from __future__ import annotations

import base64
import ipaddress
import json
import re
import urllib.parse
from pathlib import Path
from typing import Any

import yaml

SS_CIPHERS = {
    "aes-128-gcm", "aes-192-gcm", "aes-256-gcm", "chacha20-ietf-poly1305",
    "2022-blake3-aes-128-gcm", "2022-blake3-aes-256-gcm", "2022-blake3-chacha20-poly1305",
}
NETWORKS = {"tcp", "ws", "grpc", "http", "h2"}
TYPES = {"vless", "vmess", "trojan", "ss", "hysteria2", "tuic"}
DOMAIN_RE = re.compile(r"[A-Za-z0-9._-]+\.[A-Za-z]{2,}")


def b64decode_any(text: str) -> bytes:
    s = "".join(text.split()).replace("-", "+").replace("_", "/")
    s += "=" * (-len(s) % 4)
    return base64.b64decode(s)


def p_vmess(uri: str) -> dict | None:
    try:
        j = json.loads(b64decode_any(uri[8:]))
        p = {"type": "vmess", "server": j["add"], "port": int(j["port"]), "uuid": j["id"],
             "alterId": int(j.get("aid", 0) or 0), "cipher": j.get("scy") or "auto",
             "name": j.get("ps") or ""}
    except Exception:
        return None
    net = j.get("net") or "tcp"
    p["network"] = net
    if str(j.get("tls", "")).lower() in ("tls", "reality"):
        p["tls"] = True
        if j.get("sni"):
            p["servername"] = j["sni"]
    if j.get("fp"):
        p["client-fingerprint"] = j["fp"]
    if net == "ws":
        p["ws-opts"] = {"path": j.get("path") or "/", "headers": {"Host": j.get("host") or j["add"]}}
    if net == "grpc":
        p["grpc-opts"] = {"grpc-service-name": j.get("path") or ""}
    return p


def p_vless(uri: str) -> dict | None:
    x = urllib.parse.urlsplit(uri)
    q = dict(urllib.parse.parse_qsl(x.query))
    try:
        p = {"type": "vless", "server": x.hostname, "port": int(x.port), "uuid": x.username,
             "name": urllib.parse.unquote(x.fragment or "")}
    except Exception:
        return None
    sec = (q.get("security") or "none").lower()
    p["network"] = q.get("type") or "tcp"
    if sec in ("tls", "reality"):
        p["tls"] = True
        for src, dst in (("sni", "servername"), ("fp", "client-fingerprint"), ("flow", "flow")):
            if q.get(src):
                p[dst] = q[src]
    if sec == "reality":
        p["reality-opts"] = {"public-key": q.get("pbk", ""), "short-id": q.get("sid", "")}
    if p["network"] == "ws":
        p["ws-opts"] = {"path": q.get("path") or "/", "headers": {"Host": q.get("host") or x.hostname}}
    if p["network"] == "grpc":
        p["grpc-opts"] = {"grpc-service-name": q.get("serviceName") or ""}
    if (q.get("allowInsecure") or q.get("insecure")) in ("1", "true"):
        p["skip-cert-verify"] = True
    return p


def p_trojan(uri: str) -> dict | None:
    x = urllib.parse.urlsplit(uri)
    q = dict(urllib.parse.parse_qsl(x.query))
    try:
        p = {"type": "trojan", "server": x.hostname, "port": int(x.port),
             "password": urllib.parse.unquote(x.username or ""),
             "name": urllib.parse.unquote(x.fragment or "")}
    except Exception:
        return None
    if q.get("sni"):
        p["sni"] = q["sni"]
    p["network"] = q.get("type") or "tcp"
    if (q.get("allowInsecure") or q.get("insecure")) in ("1", "true"):
        p["skip-cert-verify"] = True
    if p["network"] == "ws":
        p["ws-opts"] = {"path": q.get("path") or "/", "headers": {"Host": q.get("host") or x.hostname}}
    if p["network"] == "grpc":
        p["grpc-opts"] = {"grpc-service-name": q.get("serviceName") or ""}
    return p


def p_ss(uri: str) -> dict | None:
    body = uri[5:]
    name = ""
    if "#" in body:
        body, frag = body.split("#", 1)
        name = urllib.parse.unquote(frag)
    body = body.split("?", 1)[0].rstrip("/")
    try:
        if "@" not in body:
            body = b64decode_any(body).decode("utf-8", "ignore")
        cred, host = body.rsplit("@", 1)
        if ":" in cred:
            method, password = cred.split(":", 1)
        else:
            method, password = b64decode_any(cred).decode("utf-8", "ignore").split(":", 1)
        h, port = host.rsplit(":", 1)
        return {"type": "ss", "server": h.strip("[]"), "port": int(port),
                "cipher": method.lower(), "password": urllib.parse.unquote(password),
                "name": name, "udp": True}
    except Exception:
        return None


def p_hy2(uri: str) -> dict | None:
    x = urllib.parse.urlsplit(uri)
    q = dict(urllib.parse.parse_qsl(x.query))
    try:
        p = {"type": "hysteria2", "server": x.hostname, "port": int(x.port or 443),
             "password": urllib.parse.unquote(x.username or ""),
             "name": urllib.parse.unquote(x.fragment or "")}
    except Exception:
        return None
    if q.get("sni"):
        p["sni"] = q["sni"]
    if q.get("obfs"):
        p["obfs"] = q["obfs"]
        p["obfs-password"] = q.get("obfs-password", "")
    if (q.get("insecure") or q.get("allowInsecure")) in ("1", "true"):
        p["skip-cert-verify"] = True
    return p


def p_tuic(uri: str) -> dict | None:
    x = urllib.parse.urlsplit(uri)
    q = dict(urllib.parse.parse_qsl(x.query))
    try:
        ui = urllib.parse.unquote(x.username or "")
        pw = urllib.parse.unquote(x.password or "")
        if not pw and ":" in ui:
            ui, pw = ui.split(":", 1)
        p = {"type": "tuic", "server": x.hostname, "port": int(x.port),
             "uuid": ui, "password": pw, "name": urllib.parse.unquote(x.fragment or "")}
    except Exception:
        return None
    if q.get("sni"):
        p["sni"] = q["sni"]
    if q.get("alpn"):
        p["alpn"] = [a for a in q["alpn"].split(",") if a]
    if (q.get("allow_insecure") or q.get("insecure")) in ("1", "true"):
        p["skip-cert-verify"] = True
    return p


PARSERS = {"vmess": p_vmess, "vless": p_vless, "trojan": p_trojan, "ss": p_ss,
           "hysteria2": p_hy2, "hy2": p_hy2, "tuic": p_tuic}


def parse_uri(uri: str) -> dict | None:
    scheme = uri.split("://", 1)[0].lower()
    fn = PARSERS.get(scheme)
    if not fn:
        return None
    try:
        return fn(uri.strip())
    except Exception:
        return None


def is_valid(node: Any, allow_insecure: bool = False) -> bool:
    """基础合法性过滤：公网主机、端口、协议必填项。

    池解析默认拒绝 skip-cert-verify（免费源里常见降级配置）；
    扫描已有订阅节点时传 allow_insecure=True，交给真实流量验证兜底。
    """
    if not isinstance(node, dict) or node.get("type") not in TYPES:
        return False
    host = node.get("server")
    if not host or not isinstance(host, str):
        return False
    try:
        if not ipaddress.ip_address(host).is_global:
            return False
    except Exception:
        if not DOMAIN_RE.fullmatch(host):
            return False
    if not allow_insecure and node.get("skip-cert-verify") in (True, "true"):
        return False
    if node.get("type") == "ss" and node.get("cipher") not in SS_CIPHERS:
        return False
    if node.get("type") == "vless" and not (node.get("tls") or node.get("reality-opts")):
        return False
    if node.get("type") == "hysteria2" and node.get("obfs") and not node.get("obfs-password"):
        return False
    if node.get("network", "tcp") not in NETWORKS:
        return False
    try:
        return 1 <= int(node.get("port", 0)) <= 65535
    except Exception:
        return False


def parse_text(text: str, src: str = "") -> list[dict]:
    """解析一段订阅文本（自动识别 YAML / base64 / URI 列表）。"""
    out: list[dict] = []
    if not text or len(text) < 10:
        return out
    head = text[:5000]
    stripped = text.lstrip("﻿ \t\r\n")
    if "proxies:" in head or stripped.startswith("proxies"):
        try:
            data = yaml.safe_load(text)
        except Exception:
            data = None
        if isinstance(data, dict):
            for p in data.get("proxies") or []:
                if isinstance(p, dict):
                    q = dict(p)
                    q["_src"] = src
                    out.append(q)
            return out
    body = text
    if "://" not in text[:300]:
        try:
            body = b64decode_any(text).decode("utf-8", "ignore")
        except Exception:
            return out
    for line in body.splitlines():
        line = line.strip().strip("'\"")
        if line.startswith("- "):
            line = line[2:].strip()
        if "://" not in line:
            continue
        p = parse_uri(line)
        if p:
            p["_src"] = src
            out.append(p)
    return out


def parse_file(path: str | Path, src: str | None = None) -> list[dict]:
    p = Path(path)
    try:
        raw = p.read_text(encoding="utf-8", errors="ignore")
    except Exception:
        return []
    return parse_text(raw, src or p.name)


def parse_dir(directory: str | Path, recursive: bool = True) -> tuple[list[dict], dict]:
    """解析目录下所有文本文件，返回（节点列表，统计）。"""
    d = Path(directory)
    nodes: list[dict] = []
    stats = {"files": 0, "empty": 0, "nodes": 0}
    if not d.exists():
        return nodes, stats
    files = sorted(d.rglob("*")) if recursive else sorted(d.glob("*"))
    for f in files:
        if not f.is_file():
            continue
        stats["files"] += 1
        try:
            if f.stat().st_size < 20:
                stats["empty"] += 1
                continue
        except OSError:
            continue
        rel = f.relative_to(d).as_posix()
        got = parse_file(f, f"src:{rel}")
        stats["nodes"] += len(got)
        nodes.extend(got)
    return nodes, stats


def merge_unique(nodes: list[dict]) -> tuple[list[dict], int]:
    """按凭据维度去重（同服务器同端口但不同凭据视为不同节点）。"""
    from .util import identity_key

    seen, out = set(), []
    for n in nodes:
        k = identity_key(n)
        if k in seen:
            continue
        seen.add(k)
        out.append(n)
    return out, len(nodes) - len(out)
