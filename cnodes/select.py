# -*- coding: utf-8 -*-
"""选点策略：电脑订阅的底座/地区直连，手机端的地区配额。"""
from __future__ import annotations

import collections

from .config import Config
from .util import endpoint_key, strip_meta

FLAGS = {"US": "🇺🇸", "JP": "🇯🇵", "HK": "🇭🇰", "NL": "🇳🇱", "RO": "🇷🇴", "DE": "🇩🇪",
         "SG": "🇸🇬", "GB": "🇬🇧", "CH": "🇨🇭", "CA": "🇨🇦", "FR": "🇫🇷", "IT": "🇮🇹",
         "SE": "🇸🇪", "FI": "🇫🇮", "TR": "🇹🇷", "BG": "🇧🇬", "EE": "🇪🇪", "PL": "🇵🇱",
         "KR": "🇰🇷", "TW": "🇹🇼", "RU": "🇷🇺", "LT": "🇱🇹", "HR": "🇭🇷"}

PHONE_TYPES = {"vless", "vmess", "trojan", "ss", "hysteria2"}
BASE_RANK = {"hysteria2": 0, "tuic": 0, "vless": 1, "trojan": 2, "ss": 3, "vmess": 4}


def pick_phone(cfg: Config, verified: list[dict]) -> list[dict]:
    """按地区配额挑选手机节点，返回 [{node,label,cc}]。"""
    ok = [p for p in verified
          if p.get("_https_ok") and p.get("type") in PHONE_TYPES and p.get("_best", 0) > 0]
    used: set = set()
    picks: list[dict] = []
    quota = int(cfg.get("phone.max_per_region", 2))

    def take(pred, n: int) -> None:
        got = 0
        for p in sorted(ok, key=lambda x: x.get("_best", 99999)):
            if got >= n:
                break
            if not pred(p):
                continue
            ep = endpoint_key(p)
            if ep in used:
                continue
            used.add(ep)
            picks.append({"node": p, "cc": p.get("_exit") or "XX"})
            got += 1

    for cc in cfg.get("phone.regions", []):
        take(lambda p, cc=cc: p.get("_exit") == cc, quota)
    extras = set(cfg.get("phone.extra_regions", []))
    if extras:
        take(lambda p: p.get("_exit") in extras, quota)

    counter: collections.Counter = collections.Counter()
    for item in picks:
        cc = item["cc"]
        counter[cc] += 1
        node = item["node"]
        item["label"] = (f"{FLAGS.get(cc, cc)} {cc} {counter[cc]:02d} "
                         f"{node['type']} {node.get('_best', 0) / 1000:.1f}s")
    return picks


def compose_pc(cfg: Config, verified: list[dict], sub: dict) -> tuple[dict, dict]:
    """在现有订阅基础上重建电脑端订阅，返回（订阅 dict，统计信息）。"""
    pc = cfg["pc"]
    surv = [p for p in verified if p.get("_https_ok") and p.get("_best", 0) > 0]
    best_of = {endpoint_key(p): p.get("_best", 99999) for p in surv}
    alive = set(best_of)

    old_proxies = list(sub.get("proxies") or [])
    kept, dropped = [], []
    for p in old_proxies:
        ep = endpoint_key(p)
        chained = bool(p.get("dialer-proxy"))
        is_base = p["name"].startswith("BASE")
        if chained:
            kept.append(p)
        elif ep in alive and (not is_base or best_of[ep] <= int(pc["keep_base_max_ms"])):
            kept.append(p)
        else:
            dropped.append(p["name"])

    bases = [p for p in kept if p["name"].startswith("BASE")]
    base_eps = {endpoint_key(p) for p in bases}
    used_names = {p["name"] for p in kept}

    def new_base_name(kind: str) -> str:
        i = 0
        while f"BASE{i}-{kind}" in used_names:
            i += 1
        name = f"BASE{i}-{kind}"
        used_names.add(name)
        return name

    candidates = [p for p in surv
                  if endpoint_key(p) not in base_eps
                  and p.get("_best", 99999) <= int(pc["base_max_ms"])
                  and p.get("type") in BASE_RANK]
    candidates.sort(key=lambda p: (BASE_RANK.get(p["type"], 9), p.get("_best", 99999)))
    picked_bases = []
    used_servers = {str(b["server"]).lower() for b in bases}
    for p in candidates:
        if len(bases) + len(picked_bases) >= int(pc["max_bases"]):
            break
        srv = str(p["server"]).lower()
        if srv in used_servers:
            continue
        used_servers.add(srv)
        q = strip_meta(p)
        q.pop("dialer-proxy", None)
        q["name"] = new_base_name(q["type"])
        picked_bases.append(q)
    bases.extend(picked_bases)
    # 新底座同样不能被地区直连重复选中（同一端点只能出现一次）
    base_eps |= {endpoint_key(p) for p in picked_bases}
    base_names = [b["name"] for b in bases]

    chained = [p for p in kept if p.get("dialer-proxy")]
    if not bases and chained:
        dropped.extend(p["name"] for p in chained)
        chained = []

    existing_direct = [p for p in kept if not p.get("dialer-proxy") and not p["name"].startswith("BASE")]
    # 历史直连可能与底座同端点（用于保留 HK/US 地区分组），这里只保证本轮新增不重复
    existing_eps = {endpoint_key(p) for p in existing_direct} | base_eps
    counter: collections.Counter = collections.Counter()
    for p in existing_direct:
        for cc in pc["regions"]:
            if p["name"].startswith(cc):
                counter[cc] += 1
                break

    new_direct = []
    for cc in pc["regions"]:
        got = 0
        for p in sorted([x for x in surv if x.get("_exit") == cc], key=lambda x: x.get("_best", 99999)):
            if got >= int(pc["direct_per_region"]):
                break
            if p.get("_best", 99999) > int(pc["direct_max_ms"]):
                continue
            ep = endpoint_key(p)
            if ep in existing_eps:
                continue
            existing_eps.add(ep)
            counter[cc] += 1
            got += 1
            q = strip_meta(p)
            q.pop("dialer-proxy", None)
            q["name"] = f"{cc}{counter[cc]:02d}-{q['type']}-direct-{p['_best'] / 1000:.2f}s"
            new_direct.append(q)

    proxies = bases + existing_direct + new_direct + chained
    seen_names, uniq = set(), []
    for p in proxies:
        if p["name"] in seen_names:
            continue
        seen_names.add(p["name"])
        uniq.append(p)
    proxies = uniq
    if not proxies:
        raise SystemExit("没有可用节点，取消构建")
    names = [p["name"] for p in proxies]
    direct_names = [p["name"] for p in existing_direct + new_direct]

    regions_present = []
    group_regions = pc.get("group_regions") or ["US", "JP", "HK"]
    for cc in group_regions:
        got = [n for n in names if n.startswith(cc)]
        if got:
            regions_present.append((cc, got))

    main = pc["group_main"]
    auto = pc["group_auto"]
    groups = [{"name": main, "type": "select", "proxies": []}]
    auto_names = [auto]
    for cc, got in regions_present:
        auto_names.append(f"{FLAGS.get(cc, cc)} {cc}自动")

    others = [n for n in names if n not in direct_names and n not in base_names]
    main_proxies = auto_names + direct_names + others + base_names + ["DIRECT"]
    groups[0]["proxies"] = [n for n in dict.fromkeys(main_proxies)]

    test_url = str(cfg.get("clash.test_url"))
    groups.append({"name": auto, "type": "url-test", "proxies": names,
                   "url": test_url, "interval": 300, "tolerance": 200})
    for cc, got in regions_present:
        groups.append({"name": f"{FLAGS.get(cc, cc)} {cc}自动", "type": "url-test", "proxies": got,
                       "url": test_url, "interval": 300, "tolerance": 200})
    if base_names:
        groups.append({"name": pc["group_base"], "type": "url-test", "proxies": base_names,
                       "url": test_url, "interval": 120, "tolerance": 150})

    data = dict(sub)
    data["proxies"] = proxies
    data["proxy-groups"] = groups
    info = {
        "surv": len(surv),
        "bases": base_names,
        "new_bases": [p["name"] for p in picked_bases],
        "dropped": dropped,
        "new_direct": [p["name"] for p in new_direct],
        "counts": dict(collections.Counter(
            (p.get("_exit") or "?") for p in surv)),
        "total": len(proxies),
    }
    return data, info


def summarize_regions(nodes: list[dict]) -> str:
    c = collections.Counter(p.get("_exit") for p in nodes)
    return ", ".join(f"{k}:{v}" for k, v in c.most_common())
