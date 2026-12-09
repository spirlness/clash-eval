# -*- coding: utf-8 -*-
"""用 Python 参考实现重新生成 expected.json（Rust select E2E 对照）。

用法（仓库根目录）：
    F:/conda/python.exe rust/fixtures/select/generate_expected.py

输入是本目录的 verified.json / subscription.yaml，输出覆盖本目录的
expected.json；使用内置默认配置（不读取 config/settings.yaml）。
"""
from __future__ import annotations

import copy
import json
import sys
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT))

from cnodes.config import Config, DEFAULTS  # noqa: E402
from cnodes.select import compose_pc, pick_phone, summarize_regions  # noqa: E402


def main() -> None:
    verified = json.loads((HERE / "verified.json").read_text(encoding="utf-8"))
    subscription = yaml.safe_load((HERE / "subscription.yaml").read_text(encoding="utf-8"))
    cfg = Config(copy.deepcopy(DEFAULTS), None)

    picks = pick_phone(cfg, verified)
    data, info = compose_pc(cfg, verified, subscription)
    groups = [
        {key: group[key] for key in ("name", "type", "proxies", "url", "interval", "tolerance")
         if key in group}
        for group in data["proxy-groups"]
    ]
    expected = {
        "phone": [
            {
                "label": pick["label"],
                "cc": pick["cc"],
                "server": pick["node"].get("server"),
                "port": pick["node"].get("port"),
                "type": pick["node"].get("type"),
            }
            for pick in picks
        ],
        "pc": {
            "data": data,
            "proxies": [proxy["name"] for proxy in data["proxies"]],
            "groups": groups,
            "info": {
                "surv": info["surv"],
                "bases": info["bases"],
                "new_bases": info["new_bases"],
                "dropped": info["dropped"],
                "new_direct": info["new_direct"],
                "counts": dict(info["counts"]),
                "total": info["total"],
            },
        },
        "summary": summarize_regions(verified),
    }
    target = HERE / "expected.json"
    tmp = target.with_suffix(target.suffix + ".tmp")
    tmp.write_text(json.dumps(expected, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.replace(target)


if __name__ == "__main__":
    main()
