# -*- coding: utf-8 -*-
"""候选池：解析当天全部源，合并历史基础池，算出当天新增端点。"""
from __future__ import annotations

import collections
from pathlib import Path

from .util import log
from .config import Config
from .parsing import is_valid, merge_unique, parse_dir
from .state import Run
from .util import endpoint_key, read_json, write_json


def run(cfg: Config, run_dir: Run, args) -> dict:
    src_dir = Path(getattr(args, "dir", None) or run_dir.file("sources"))
    nodes, stats = parse_dir(src_dir)
    log(f"解析 {stats['files']} 个文件，原始条目 {len(nodes)}")
    valid = [p for p in nodes if is_valid(p)]
    log(f"基础校验通过 {len(valid)}（拒绝 {len(nodes) - len(valid)}）")
    merged, dup = merge_unique(valid)
    log(f"凭据去重后 {len(merged)}（重复 {dup}）")

    base_path = Path(getattr(args, "base", None) or cfg.path("paths.data") / "pools" / "base.json")
    base = read_json(base_path, []) or []
    base_eps = {endpoint_key(p) for p in base}
    new = [p for p in merged if endpoint_key(p) not in base_eps]
    union = base + new

    write_json(run_dir.file("pool.json"), union)
    write_json(run_dir.file("new.json"), new)
    info = {
        "files": stats["files"],
        "raw": len(nodes),
        "valid": len(valid),
        "unique": len(merged),
        "base": len(base),
        "new": len(new),
        "union": len(union),
        "types": dict(collections.Counter(p.get("type") for p in merged)),
    }
    write_json(run_dir.file("pool-stats.json"), info)
    log(f"新增端点 {len(new)}，合并后池 {len(union)}")
    log("类型：" + str(info["types"]))
    return info
