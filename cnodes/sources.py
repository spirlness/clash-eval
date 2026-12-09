# -*- coding: utf-8 -*-
"""免费订阅源下载。源清单格式：名称<TAB>URL，每行一个。"""
from __future__ import annotations

import gzip
import re
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from . import net
from .util import log
from .config import Config
from .util import human_bytes

SAFE_RE = re.compile(r"[^A-Za-z0-9._-]+")


def load_sources(path: str | Path) -> list[tuple[str, str]]:
    out = []
    for line in Path(path).read_text(encoding="utf-8", errors="ignore").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) == 2 and parts[1].startswith("http"):
            out.append((parts[0], parts[1]))
        elif line.startswith("http"):
            out.append((f"src{len(out) + 1}", line))
    return out


def fetch_all(cfg: Config, sources: list[tuple[str, str]], outdir: str | Path,
              workers: int | None = None) -> dict:
    out = Path(outdir)
    out.mkdir(parents=True, exist_ok=True)
    workers = workers or int(cfg.get("fetch.workers", 6))
    results = {"ok": 0, "fail": 0, "bytes": 0, "errors": []}

    def one(item: tuple[str, str]) -> tuple[str, int, str | None]:
        name, url = item
        try:
            raw = net.fetch(url, cfg)
            if raw[:2] == b"\x1f\x8b":
                raw = gzip.decompress(raw)
            fn = SAFE_RE.sub("_", name)[:60] or "src"
            (out / fn).write_bytes(raw)
            return name, len(raw), None
        except Exception as e:
            return name, 0, f"{type(e).__name__}: {e}"

    with ThreadPoolExecutor(max_workers=workers) as ex:
        for name, size, err in ex.map(one, sources):
            if err:
                results["fail"] += 1
                results["errors"].append(f"{name}: {err}")
                log(f"  FAIL {name:<22} {err}")
            else:
                results["ok"] += 1
                results["bytes"] += size
                log(f"  OK   {name:<22} {human_bytes(size)}")
    log(f"下载完成：成功 {results['ok']}，失败 {results['fail']}，共 {human_bytes(results['bytes'])}")
    if results["ok"] == 0:
        raise SystemExit("全部源下载失败，请检查网络/代理与源清单")
    return results
