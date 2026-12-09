# -*- coding: utf-8 -*-
"""电脑端订阅构建与下发（Clash Verge / mihomo）。

默认只生成预览（data/runs/<run>/pc-preview.yaml），加 --apply 才写线上订阅、
同步 Clash Verge profile、热加载并复核。所有写操作前自动备份。
"""
from __future__ import annotations

import json
import shutil
import time
import urllib.parse
from pathlib import Path

from . import net
from .util import log
from .config import Config
from .core import fix_subscription
from .select import compose_pc
from .state import Run
from .util import dump_yaml, load_yaml, read_json, stamp, yaml_text


def _delay(cfg: Config, name: str, rounds: int = 2, timeout: int = 7000) -> tuple[list[int], int]:
    q = urllib.parse.quote(name, safe="")
    url = (f"/proxies/{q}/delay?timeout={timeout}&url="
           + urllib.parse.quote(str(cfg.get("clash.test_url")), safe=""))
    rs = []
    for _ in range(rounds):
        try:
            rs.append(int(json.loads(net.api(cfg, url, timeout=timeout / 1000 + 6)).get("delay", -1)))
        except Exception:
            rs.append(-1)
    good = [x for x in rs if x > 0]
    return rs, (min(good) if good else -1)


def _prune_empty_groups(data: dict) -> bool:
    changed = False
    while True:
        groups = data.get("proxy-groups") or []
        empty = {g["name"] for g in groups if not g.get("proxies")}
        if not empty:
            return changed
        data["proxy-groups"] = [g for g in groups if g["name"] not in empty]
        for g in data["proxy-groups"]:
            g["proxies"] = [x for x in g["proxies"] if x not in empty]
        changed = True


def _ensure_groups(data: dict) -> None:
    """dialer-proxy 指向的组必须存在，否则丢掉链路节点。"""
    for _ in range(20):
        groups = {g["name"] for g in data.get("proxy-groups") or []}
        names = {p["name"] for p in data.get("proxies") or []}
        dropped = set()
        keep = []
        for p in data.get("proxies") or []:
            ref = p.get("dialer-proxy")
            if ref and ref not in groups and ref not in names:
                log(f"  丢弃链路节点 {p['name']}（依赖的 {ref} 不存在）")
                dropped.add(p["name"])
                continue
            keep.append(p)
        if not dropped:
            return
        data["proxies"] = keep
        for g in data.get("proxy-groups") or []:
            g["proxies"] = [x for x in g["proxies"] if x not in dropped]
        _prune_empty_groups(data)


def build(cfg: Config, run_dir: Run, args) -> dict:
    verified = read_json(run_dir.file("verified.json"), None)
    if verified is None:
        raise SystemExit(f"{run_dir.name} 缺少 verified.json，请先运行 `python -m cnodes verify`")
    sub = load_yaml(cfg.require("clash.subscription"))
    if not isinstance(sub, dict) or not sub.get("proxies"):
        raise SystemExit("线上订阅为空或格式异常")

    data, info = compose_pc(cfg, verified, sub)
    log(f"存活直连 {info['surv']}，出口 {info['counts']}")
    log(f"底座 {len(info['bases'])}：{info['bases']}")
    log(f"新增底座 {info['new_bases']}")
    log(f"新增直连 {info['new_direct']}")
    if info["dropped"]:
        log(f"移除失效节点 {info['dropped']}")

    workdir = run_dir.path / "work"
    data, invalid = fix_subscription(cfg, data, workdir, "pc")
    if invalid:
        log(f"内核校验再剔除 {len(invalid)} 条：{invalid}")
    _ensure_groups(data)

    preview = run_dir.file("pc-preview.yaml")
    dump_yaml(preview, data)
    log(f"预览已写入 {preview}（{len(data['proxies'])} 个节点，{len(data['proxy-groups'])} 个分组）")

    if not getattr(args, "apply", False):
        log("dry-run：未改动线上订阅。确认后加 --apply 下发。")
        return info

    _apply(cfg, data, run_dir, prune=not getattr(args, "no_prune", False))
    return info


def _apply(cfg: Config, data: dict, run_dir: Run, prune: bool = True) -> None:
    sub_path = Path(cfg.require("clash.subscription"))
    profile_path = Path(cfg.require("clash.profile"))
    runtime_path = Path(cfg.require("clash.runtime"))
    backup_root = cfg.get("paths.backup")
    backup_dir = (cfg.path("paths.backup") if backup_root else run_dir.file("backup")) / f"clash-verge-maint-{stamp()}"
    backup_dir.mkdir(parents=True, exist_ok=True)
    for src in (sub_path, profile_path, runtime_path):
        if src.exists():
            shutil.copy2(src, backup_dir / src.name)
    log(f"已备份到 {backup_dir}")

    old_runtime = load_yaml(runtime_path) if runtime_path.exists() else None
    try:
        dump_yaml(sub_path, data)
        shutil.copyfile(sub_path, profile_path)

        runtime = load_yaml(runtime_path) if runtime_path.exists() else {}
        for key in ("proxies", "proxy-groups", "rules"):
            runtime[key] = data[key]
        runtime["find-process-mode"] = "off"
        runtime["mode"] = "global"
        runtime.setdefault("tun", {})["enable"] = bool(cfg.get("clash.tun", True))
        dump_yaml(runtime_path, runtime)

        net.api(cfg, "/configs?force=true", "PUT", {"payload": yaml_text(runtime)}, timeout=40)
        net.api(cfg, "/configs", "PATCH", {"mode": "global"})
        time.sleep(2)

        if prune:
            bad: list[str] = []
            log("全量复核：")
            for p in data["proxies"]:
                rs, best = _delay(cfg, p["name"])
                log(f"  {p['name']:34s} {str(rs):<16s} {best if best > 0 else 'FAIL'}")
                if best <= 0:
                    bad.append(p["name"])
            if bad:
                log(f"剔除失效 {bad}")
                data["proxies"] = [p for p in data["proxies"] if p["name"] not in bad]
                for g in data["proxy-groups"]:
                    g["proxies"] = [n for n in g["proxies"] if n not in bad]
                _prune_empty_groups(data)
                _ensure_groups(data)
                if not data["proxies"] or not data["proxy-groups"]:
                    raise RuntimeError("复核后订阅为空，取消下发")
                dump_yaml(sub_path, data)
                shutil.copyfile(sub_path, profile_path)
                runtime = load_yaml(runtime_path)
                for key in ("proxies", "proxy-groups", "rules"):
                    runtime[key] = data[key]
                dump_yaml(runtime_path, runtime)
                net.api(cfg, "/configs?force=true", "PUT", {"payload": yaml_text(runtime)}, timeout=40)
                net.api(cfg, "/configs", "PATCH", {"mode": "global"})
                time.sleep(1)
    except Exception:
        log("下发失败，回滚到备份……")
        for src in (sub_path, profile_path, runtime_path):
            bak = backup_dir / src.name
            if bak.exists():
                shutil.copy2(bak, src)
        if old_runtime:
            try:
                net.api(cfg, "/configs?force=true", "PUT", {"payload": yaml_text(old_runtime)}, timeout=40)
            except Exception:
                pass
        raise

    try:
        auto_group = cfg.get("pc.group_auto")
        target = auto_group if any(g["name"] == auto_group for g in data["proxy-groups"]) else data["proxy-groups"][0]["name"]
        net.api(cfg, "/proxies/GLOBAL", "PUT", {"name": target})
    except Exception as e:
        log(f"设置 GLOBAL 失败：{e}")
    time.sleep(1)
    try:
        now = json.loads(net.api(cfg, "/proxies/GLOBAL")).get("now")
    except Exception:
        now = "?"
    log(f"GLOBAL = {now}")
    log(f"线上节点 {len(data['proxies'])}，分组 " +
        ", ".join(f"{g['name']}({len(g['proxies'])})" for g in data["proxy-groups"]))
