# -*- coding: utf-8 -*-
"""通用小工具：日志、JSON/YAML 读写、时间戳、节点键。"""
from __future__ import annotations

import json
import os
import sys
import time
from datetime import datetime
from pathlib import Path
from typing import Any, Iterable

import yaml

_LOG_FILE: Path | None = None


def set_log(path: str | Path | None) -> None:
    global _LOG_FILE
    _LOG_FILE = Path(path) if path else None
    if _LOG_FILE:
        _LOG_FILE.parent.mkdir(parents=True, exist_ok=True)


def log(msg: str = "") -> None:
    line = f"[{datetime.now().strftime('%H:%M:%S')}] {msg}"
    print(line, flush=True)
    if _LOG_FILE:
        with open(_LOG_FILE, "a", encoding="utf-8") as f:
            f.write(line + "\n")


def now_tag() -> str:
    return datetime.now().strftime("%Y%m%d-%H%M")


def stamp() -> str:
    return datetime.now().strftime("%Y%m%d-%H%M%S")


def today() -> str:
    return datetime.now().strftime("%Y%m%d")


def read_json(path: str | Path, default: Any = None) -> Any:
    p = Path(path)
    if not p.exists():
        return default
    with open(p, encoding="utf-8") as f:
        return json.load(f)


def write_json(path: str | Path, obj: Any) -> Path:
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    tmp = p.with_suffix(p.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(obj, f, ensure_ascii=False, indent=1)
    os.replace(tmp, p)
    return p


def load_yaml(path: str | Path) -> Any:
    with open(path, encoding="utf-8") as f:
        return yaml.safe_load(f)


def dump_yaml(path: str | Path, obj: Any) -> Path:
    p = Path(path)
    p.parent.mkdir(parents=True, exist_ok=True)
    tmp = p.with_suffix(p.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        yaml.safe_dump(obj, f, allow_unicode=True, sort_keys=False, width=1000)
    os.replace(tmp, p)
    return p


def yaml_text(obj: Any) -> str:
    return yaml.safe_dump(obj, allow_unicode=True, sort_keys=False, width=1000)


def endpoint_key(node: dict) -> tuple[str, int]:
    return str(node.get("server", "")).lower(), int(node.get("port", 0) or 0)


def identity_key(node: dict) -> tuple:
    return (
        node.get("type"),
        str(node.get("server", "")).lower(),
        int(node.get("port", 0) or 0),
        str(node.get("uuid") or node.get("password") or ""),
    )


def strip_meta(node: dict) -> dict:
    return {k: v for k, v in node.items() if not k.startswith("_")}


def chunks(items: list, size: int) -> Iterable[list]:
    for i in range(0, len(items), size):
        yield items[i:i + size]


def human_bytes(n: int) -> str:
    for unit in ("B", "KB", "MB", "GB"):
        if n < 1024 or unit == "GB":
            return f"{n:.1f}{unit}"
        n /= 1024
    return f"{n:.1f}GB"


def ensure_utf8_console() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass


def sleep_until(deadline: float) -> None:
    delay = deadline - time.time()
    if delay > 0:
        time.sleep(delay)
