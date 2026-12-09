# -*- coding: utf-8 -*-
"""手机端产物：Shadowrocket 节点 URI、二维码、订阅页、zip。

输出目录就是 HTTP 服务的根目录，订阅地址形如
http://<局域网IP>:59192/shadowrocket-sub.txt
"""
from __future__ import annotations

import base64
import json
import re
import socket
import sys
import urllib.parse
import zipfile
from pathlib import Path

try:
    import segno
except ImportError:  # 使用内置副本，保证离线可用
    sys.path.insert(0, str(Path(__file__).resolve().parent / "_vendor"))
    import segno

from .util import log
from .config import Config
from .select import pick_phone
from .state import Run
from .util import read_json

PNG_RE = re.compile(r"^\d{2}-[A-Za-z0-9]+\.png$")


def q(s: object, safe: str = "") -> str:
    return urllib.parse.quote(str(s), safe=safe)


def lan_ip(cfg: Config) -> str:
    host = str(cfg.get("phone.host", "auto"))
    if host and host != "auto":
        return host
    ips: set[str] = set()
    try:
        for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
            ip = info[4][0]
            if ip.startswith(("192.168.", "10.", "172.")):
                ips.add(ip)
    except Exception:
        pass
    for prefix in ("192.168.", "10.", "172."):
        for ip in sorted(ips):
            if ip.startswith(prefix):
                return ip
    return sorted(ips)[0] if ips else "127.0.0.1"


def sub_url(cfg: Config) -> str:
    return f"http://{lan_ip(cfg)}:{int(cfg.get('phone.port', 59192))}/shadowrocket-sub.txt"


def vless_uri(p: dict, label: str) -> str:
    pr = {"type": p.get("network") or "tcp", "encryption": "none"}
    if p.get("tls"):
        ro = p.get("reality-opts") or {}
        if ro:
            pr["security"] = "reality"
            pr["pbk"] = ro.get("public-key", "")
            if ro.get("short-id"):
                pr["sid"] = ro["short-id"]
        else:
            pr["security"] = "tls"
        if p.get("servername"):
            pr["sni"] = p["servername"]
        if p.get("client-fingerprint"):
            pr["fp"] = p["client-fingerprint"]
        if p.get("flow"):
            pr["flow"] = p["flow"]
    else:
        pr["security"] = "none"
    if p.get("network") == "ws":
        wo = p.get("ws-opts") or {}
        pr["host"] = (wo.get("headers") or {}).get("Host", p["server"])
        pr["path"] = wo.get("path", "/")
    if p.get("network") == "grpc":
        pr["serviceName"] = (p.get("grpc-opts") or {}).get("grpc-service-name", "")
    qs = "&".join(f"{k}={q(v)}" for k, v in pr.items())
    return f"vless://{p['uuid']}@{p['server']}:{p['port']}?{qs}#{q(label)}"


def vmess_uri(p: dict, label: str) -> str:
    net = p.get("network") or "tcp"
    j = {"v": "2", "ps": label, "add": p["server"], "port": str(p["port"]),
         "id": p["uuid"], "aid": str(p.get("alterId", 0)), "scy": p.get("cipher", "auto"),
         "net": net, "type": "none", "host": "", "path": "",
         "tls": "tls" if p.get("tls") else "", "sni": p.get("servername", "")}
    if net == "ws":
        wo = p.get("ws-opts") or {}
        j["path"] = wo.get("path", "/")
        j["host"] = (wo.get("headers") or {}).get("Host", p["server"])
    if net == "grpc":
        j["path"] = (p.get("grpc-opts") or {}).get("grpc-service-name", "")
    return "vmess://" + base64.b64encode(json.dumps(j, ensure_ascii=False).encode()).decode()


def trojan_uri(p: dict, label: str) -> str:
    pr = {}
    if p.get("sni"):
        pr["sni"] = p["sni"]
    if p.get("network") == "ws":
        wo = p.get("ws-opts") or {}
        pr["type"] = "ws"
        pr["host"] = (wo.get("headers") or {}).get("Host", p["server"])
        pr["path"] = wo.get("path", "/")
    if p.get("network") == "grpc":
        pr["type"] = "grpc"
        pr["serviceName"] = (p.get("grpc-opts") or {}).get("grpc-service-name", "")
    qs = ("?" + "&".join(f"{k}={q(v)}" for k, v in pr.items())) if pr else ""
    return f"trojan://{q(p['password'], safe='')}@{p['server']}:{p['port']}{qs}#{q(label)}"


def ss_uri(p: dict, label: str) -> str:
    cred = base64.urlsafe_b64encode(f"{p['cipher']}:{p['password']}".encode()).decode().rstrip("=")
    return f"ss://{cred}@{p['server']}:{p['port']}#{q(label)}"


def hy2_uri(p: dict, label: str) -> str:
    sni = p.get("sni") or p["server"]
    extra = ""
    if p.get("obfs"):
        extra = f"&obfs={q(p['obfs'])}&obfs-password={q(p.get('obfs-password', ''))}"
    return (f"hysteria2://{q(p['password'], safe='')}@{p['server']}:{p['port']}"
            f"?sni={q(sni)}&insecure=0{extra}#{q(label)}")


BUILDERS = {"vless": vless_uri, "vmess": vmess_uri, "trojan": trojan_uri,
            "ss": ss_uri, "hysteria2": hy2_uri}


def build(cfg: Config, run_dir: Run, args) -> list[dict]:
    verified = read_json(run_dir.file("verified.json"), None)
    if verified is None:
        raise SystemExit(f"{run_dir.name} 缺少 verified.json，请先运行 `python -m cnodes verify`")
    out = Path(getattr(args, "out", None) or cfg.path("paths.output"))
    out.mkdir(parents=True, exist_ok=True)

    picks = pick_phone(cfg, verified)
    items = []
    for pick in picks:
        p, label = pick["node"], pick["label"]
        fn = BUILDERS.get(p["type"])
        if not fn:
            continue
        items.append({"label": label, "type": p["type"], "uri": fn(p, label),
                      "desc": f"{p['type']} · {p['server']}:{p['port']}"})
    if not items:
        raise SystemExit("没有通过真实流量验证的手机节点，未生成产物")
    log(f"手机节点 {len(items)}：")
    for it in items:
        log(f"  {it['label']} -> {it['desc']}")

    for f in out.iterdir():
        if f.is_file() and (f.name == "00-subscription.png" or PNG_RE.match(f.name)):
            f.unlink()

    pngs = []
    for i, it in enumerate(items, 1):
        fn = out / f"{i:02d}-{it['type']}.png"
        segno.make(it["uri"], error="m").save(str(fn), scale=7, border=3,
                                              dark="#111111", light="#ffffff")
        it["png"] = fn
        pngs.append(fn)

    txt = "\n".join(it["uri"] for it in items)
    (out / "shadowrocket-nodes.txt").write_text(txt + "\n", encoding="utf-8")
    (out / "shadowrocket-sub.txt").write_text(
        base64.b64encode(txt.encode()).decode() + "\n", encoding="utf-8")

    url = sub_url(cfg)
    segno.make(url, error="m").save(str(out / "00-subscription.png"), scale=7, border=3,
                                    dark="#111111", light="#ffffff")

    cards = []
    b64 = base64.b64encode((out / "00-subscription.png").read_bytes()).decode()
    cards.append(f"""<div class="card sub-card"><div class="hd">📲 一键订阅（{len(items)} 条）</div>
      <div class="ty">{url}</div>
      <div class="st">手机与电脑需同一 Wi-Fi</div>
      <img src="data:image/png;base64,{b64}" alt="subscription"></div>""")
    for it in items:
        b64 = base64.b64encode(it["png"].read_bytes()).decode()
        cards.append(f"""<div class="card"><div class="hd">{it['label']}</div>
      <div class="ty">{it['desc']}</div>
      <img src="data:image/png;base64,{b64}" alt="{it['label']}"></div>""")

    date = run_dir.name[:8]
    date = f"{date[:4]}-{date[4:6]}-{date[6:8]}" if len(date) == 8 else run_dir.name
    html = f"""<!doctype html><html lang="zh"><head><meta charset="utf-8">
<title>{cfg.get('phone.title')}</title>
<style>
body{{font-family:-apple-system,Segoe UI,Microsoft YaHei,sans-serif;background:#f5f6f8;color:#1a1a1a;margin:0;padding:28px}}
h1{{font-size:20px;margin:0 0 4px}}
p.sub{{color:#666;font-size:13px;margin:0 0 22px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(300px,1fr));gap:18px;max-width:1100px}}
.card{{background:#fff;border-radius:12px;padding:16px 16px 18px;box-shadow:0 1px 3px rgba(0,0,0,.07);text-align:center}}
.sub-card{{border:2px solid #0a7d33}}
.hd{{font-weight:600;font-size:15px;margin-bottom:2px}}
.ty{{color:#888;font-size:11px;margin-bottom:6px;word-break:break-all}}
.st{{font-size:12px;font-weight:600;color:#0a7d33;margin-bottom:10px}}
img{{width:100%;max-width:260px;height:auto;image-rendering:pixelated}}
</style></head><body>
<h1>{cfg.get('phone.title')} · {date} 维护后</h1>
<p class="sub">{len(items)} 条直连节点 · 全部真实流量验证通过 · 香港/美国/日本优先 · 顶部订阅码扫一次全导入</p>
<div class="grid">{''.join(cards)}</div>
</body></html>"""
    (out / "index.html").write_text(html, encoding="utf-8")

    with zipfile.ZipFile(out / "shadowrocket-qr.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for f in pngs + [out / "00-subscription.png", out / "shadowrocket-nodes.txt",
                         out / "shadowrocket-sub.txt"]:
            z.write(f, f.name)

    log(f"已写入 {out}（订阅地址 {url}）")
    return items
