# -*- coding: utf-8 -*-
"""配置加载：config/settings.yaml 覆盖内置默认值。

所有相对路径都相对于项目根目录解析；配置文件本身可以用 CNODES_CONFIG
环境变量指定。带凭据的 settings.yaml 不应提交或外发。
"""
from __future__ import annotations

import copy
import os
from pathlib import Path
from typing import Any

import yaml

ROOT = Path(__file__).resolve().parent.parent
CONFIG_FILE = ROOT / "config" / "settings.yaml"
EXAMPLE_FILE = ROOT / "config" / "settings.example.yaml"

DEFAULTS: dict[str, Any] = {
    "paths": {
        "data": "data",
        "output": "output/shadowrocket",
        "coretest": "coretest",
        "backup": "",
    },
    "clash": {
        "exe": r"C:\Program Files\Clash Verge\verge-mihomo.exe",
        "controller": "http://127.0.0.1:9097",
        "secret": "",
        "subscription": "",
        "profile": "",
        "runtime": "",
        "test_url": "https://www.gstatic.com/generate_204",
        "tun": True,
    },
    "temp_core": {
        "port": 9099,
        "secret": "x",
        "mixed_port": 7893,
    },
    "network": {
        "proxy": "http://127.0.0.1:7897",
        "control_target": "1.2.3.4:443",
        "control_min_ms": 1500,
        "fetch_proxy_first": True,
    },
    "fetch": {"workers": 6, "timeout": 30},
    "scan": {
        "tcp_workers": 200,
        "tcp_timeout": 2.2,
        "handshake_workers": 80,
        "refine_workers": 24,
        "delay_timeout": 6000,
        "refine_rounds": 2,
    },
    "verify": {
        "max_ms": 4000,
        "top_extra": 14,
        "require": {"gstatic": 204, "google": 204, "cf": 200},
    },
    "pc": {
        "max_bases": 4,
        "base_max_ms": 3500,
        "keep_base_max_ms": 800,
        "direct_max_ms": 4000,
        "direct_per_region": 3,
        "regions": ["US", "JP", "HK", "NL", "RO", "DE"],
        "group_regions": ["US", "JP", "HK"],
        "group_main": "🚀 精选节点",
        "group_auto": "⚡ 自动优选",
        "group_base": "🧱 链路底座",
    },
    "phone": {
        "port": 59192,
        "host": "auto",
        "max_per_region": 2,
        "regions": ["HK", "US", "JP"],
        "extra_regions": ["SG", "NL", "DE", "GB", "CH", "CA", "FR", "SE", "FI"],
        "title": "Shadowrocket 节点二维码",
    },
}


def _deep_merge(base: dict, over: dict) -> dict:
    out = copy.deepcopy(base)
    for key, value in (over or {}).items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _deep_merge(out[key], value)
        else:
            out[key] = value
    return out


class Config:
    """点号访问的配置对象，例如 cfg.get("clash.exe")。"""

    def __init__(self, data: dict[str, Any], source: Path | None = None):
        self.data = data
        self.source = source

    def __getitem__(self, key: str) -> Any:
        return self.data[key]

    def get(self, dotted: str, default: Any = None) -> Any:
        cur: Any = self.data
        for part in dotted.split("."):
            if not isinstance(cur, dict) or part not in cur:
                return default
            cur = cur[part]
        return cur

    def path(self, dotted: str, default: str | None = None) -> Path:
        raw = self.get(dotted, default)
        if raw is None:
            raise KeyError(f"缺少配置项 paths.{dotted}")
        p = Path(os.path.expandvars(str(raw)))
        return p if p.is_absolute() else (ROOT / p)

    def require(self, dotted: str) -> str:
        value = self.get(dotted)
        if not value:
            raise SystemExit(f"配置缺少 {dotted}，请在 config/settings.yaml 中填写")
        return str(value)


def load(path: str | Path | None = None) -> Config:
    """读取配置；文件不存在时使用默认值。"""
    chosen = Path(path) if path else Path(os.environ.get("CNODES_CONFIG", CONFIG_FILE))
    data = copy.deepcopy(DEFAULTS)
    if chosen.exists():
        raw = yaml.safe_load(chosen.read_text(encoding="utf-8")) or {}
        if not isinstance(raw, dict):
            raise ValueError(f"配置文件格式错误：{chosen}")
        data = _deep_merge(data, raw)
        return Config(data, chosen)
    return Config(data, None)


def example_yaml() -> str:
    """生成 settings.example.yaml 的文本。"""
    header = (
        "# clash-eval 配置模板：复制为 config/settings.yaml 后按需修改。\n"
        "# 该文件含本机路径与 Clash 控制器密钥，不要提交或外发。\n"
    )
    return header + yaml.safe_dump(DEFAULTS, allow_unicode=True, sort_keys=False, width=120)
