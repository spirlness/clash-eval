# -*- coding: utf-8 -*-
"""运行目录（data/runs/<时间戳>）的创建与查找。"""
from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from .config import Config
from .util import now_tag


@dataclass
class Run:
    path: Path

    @property
    def name(self) -> str:
        return self.path.name

    def file(self, name: str) -> Path:
        return self.path / name

    @property
    def logs(self) -> Path:
        return self.path / "logs"

    def log_path(self, command: str) -> Path:
        return self.logs / f"{command}.log"


def runs_root(cfg: Config) -> Path:
    return cfg.path("paths.data") / "runs"


def list_runs(cfg: Config) -> list[Run]:
    root = runs_root(cfg)
    if not root.exists():
        return []
    return [Run(p) for p in sorted(root.iterdir(), reverse=True) if p.is_dir()]


def new_run(cfg: Config, tag: str | None = None) -> Run:
    root = runs_root(cfg)
    root.mkdir(parents=True, exist_ok=True)
    name = tag or now_tag()
    path = root / name
    n = 2
    while path.exists():
        path = root / f"{name}-{n}"
        n += 1
    path.mkdir(parents=True)
    (path / "logs").mkdir()
    return Run(path)


def get_run(cfg: Config, name: str | None = None) -> Run:
    if name:
        p = Path(name)
        if p.exists():
            return Run(p)
        p = runs_root(cfg) / name
        if p.exists():
            return Run(p)
        raise SystemExit(f"找不到运行目录：{name}")
    runs = list_runs(cfg)
    if not runs:
        raise SystemExit("还没有任何运行目录，请先执行 `python -m cnodes fetch`")
    return runs[0]


def latest_file(cfg: Config, filename: str, run_name: str | None = None) -> Path:
    if run_name:
        p = get_run(cfg, run_name).file(filename)
        if not p.exists():
            raise SystemExit(f"运行目录中缺少 {filename}")
        return p
    for r in list_runs(cfg):
        p = r.file(filename)
        if p.exists():
            return p
    raise SystemExit(f"所有运行目录中都找不到 {filename}")
