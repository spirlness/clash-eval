# -*- coding: utf-8 -*-
"""命令行入口：python -m cnodes <command>。"""
from __future__ import annotations

import argparse
import os
import shutil
from pathlib import Path
from types import SimpleNamespace

from . import __version__, build_pc, build_phone, config as config_mod, geo, pool, scan, server, status, verify
from . import sources as sources_mod
from .config import Config
from .state import get_run, new_run
from .util import ensure_utf8_console, log, set_log


def _run_parent() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(add_help=False)
    p.add_argument("--run", help="运行目录名（默认最近一次）")
    return p


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="cnodes",
        description="免费节点流水线：抓取 → 解析 → 扫描 → 验证 → 电脑/手机下发",
    )
    p.add_argument("--config", help="配置文件路径（默认 config/settings.yaml）")
    p.add_argument("--version", action="version", version=f"cnodes {__version__}")
    sub = p.add_subparsers(dest="command", required=True)
    rp = _run_parent()

    sp = sub.add_parser("fetch", parents=[rp], help="下载全部免费订阅源")
    sp.add_argument("--sources", help="源清单（默认 config/sources.txt）")
    sp.add_argument("--workers", type=int)
    sp.set_defaults(func=cmd_fetch)

    sp = sub.add_parser("pool", parents=[rp], help="解析源并合并候选池")
    sp.add_argument("--dir", help="源目录（默认运行目录下 sources/）")
    sp.add_argument("--base", help="历史基础池（默认 data/pools/base.json）")
    sp.set_defaults(func=cmd_pool)

    sp = sub.add_parser("geo", parents=[rp], help="标注服务器所在国（按国家筛选前使用）")
    sp.add_argument("--country", help="统计并提示该国家候选数，如 HK")
    sp.set_defaults(func=cmd_geo)

    sp = sub.add_parser("scan", parents=[rp], help="直连扫描（TCP + 握手 + 出口）")
    sp.add_argument("--country", help="只扫服务器位于该国的候选（需先 geo）")
    sp.add_argument("--all", action="store_true", help="扫描池内全部协议（默认只扫新增/UDP/reality）")
    sp.add_argument("--no-sub", action="store_true", help="不测试当前订阅里的节点")
    sp.add_argument("--limit", type=int, default=0, help="限制候选数量（调试用）")
    sp.set_defaults(func=cmd_scan)

    sp = sub.add_parser("verify", parents=[rp], help="真实流量验证")
    sp.add_argument("--limit", type=int, default=0)
    sp.set_defaults(func=cmd_verify)

    sp = sub.add_parser("build-pc", parents=[rp], help="构建电脑订阅（默认 dry-run）")
    sp.add_argument("--apply", action="store_true", help="写入线上订阅并热加载")
    sp.add_argument("--no-prune", action="store_true", help="下发后不做全量延迟复核")
    sp.set_defaults(func=cmd_build_pc)

    sp = sub.add_parser("build-phone", parents=[rp], help="生成手机端二维码与订阅")
    sp.add_argument("--out", help="输出目录（默认 output/shadowrocket）")
    sp.set_defaults(func=cmd_build_phone)

    sp = sub.add_parser("serve", help="启动订阅 HTTP 服务")
    sp.add_argument("--port", type=int)
    sp.add_argument("--bind", default="0.0.0.0")
    sp.add_argument("--dir", help="服务目录（默认 output/shadowrocket）")
    sp.set_defaults(func=cmd_serve)

    sp = sub.add_parser("status", help="查看项目与线上状态")
    sp.set_defaults(func=cmd_status)

    sp = sub.add_parser("maintain", help="一次跑完抓取→池→扫描→验证→手机→电脑")
    sp.add_argument("--sources", help="源清单（默认 config/sources.txt）")
    sp.add_argument("--apply", action="store_true", help="同时下发电脑订阅")
    sp.set_defaults(func=cmd_maintain)

    return p


def _sources_file(args) -> Path:
    return Path(getattr(args, "sources", None) or (config_mod.ROOT / "config" / "sources.txt"))


def cmd_fetch(cfg: Config, args) -> None:
    run = new_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("fetch"))
    src_file = _sources_file(args)
    if not src_file.exists():
        raise SystemExit(f"源清单不存在：{src_file}")
    shutil.copyfile(src_file, run.file("sources.txt"))
    items = sources_mod.load_sources(src_file)
    log(f"运行 {run.name}：{len(items)} 个源")
    sources_mod.fetch_all(cfg, items, run.file("sources"), getattr(args, "workers", None))
    log(f"完成：{run.path}")


def cmd_pool(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("pool"))
    pool.run(cfg, run, args)


def cmd_geo(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("geo"))
    geo.run(cfg, run, args)


def cmd_scan(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("scan"))
    scan.run(cfg, run, args)


def cmd_verify(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("verify"))
    verify.run(cfg, run, args)


def cmd_build_pc(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("build-pc"))
    build_pc.build(cfg, run, args)


def cmd_build_phone(cfg: Config, args) -> None:
    run = get_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("build-phone"))
    build_phone.build(cfg, run, args)


def cmd_serve(cfg: Config, args) -> None:
    server.serve(cfg, args)


def cmd_status(cfg: Config, args) -> None:
    status.run(cfg, args)


def cmd_maintain(cfg: Config, args) -> None:
    run = new_run(cfg, getattr(args, "run", None))
    set_log(run.log_path("maintain"))
    log(f"=== 维护运行 {run.name} ===")
    src_file = _sources_file(args)
    if not src_file.exists():
        raise SystemExit(f"源清单不存在：{src_file}")
    shutil.copyfile(src_file, run.file("sources.txt"))
    items = sources_mod.load_sources(src_file)
    log(f"[1/6] 下载 {len(items)} 个源")
    sources_mod.fetch_all(cfg, items, run.file("sources"))
    log("[2/6] 解析候选池")
    pool.run(cfg, run, SimpleNamespace(dir=None, base=None))
    log("[3/6] 直连扫描")
    scan.run(cfg, run, SimpleNamespace(country=None, all=False, no_sub=False, limit=0))
    log("[4/6] 真实流量验证")
    verify.run(cfg, run, SimpleNamespace(limit=0))
    log("[5/6] 手机端产物")
    build_phone.build(cfg, run, SimpleNamespace(out=None))
    log("[6/6] 电脑订阅")
    build_pc.build(cfg, run, SimpleNamespace(apply=bool(getattr(args, "apply", False)), no_prune=False))
    log(f"=== 完成：{run.path} ===")


def main(argv: list[str] | None = None) -> int:
    ensure_utf8_console()
    parser = build_parser()
    args = parser.parse_args(argv)
    cfg = config_mod.load(getattr(args, "config", None))
    try:
        args.func(cfg, args)
    except KeyboardInterrupt:
        log("已中断")
        return 130
    except SystemExit:
        raise
    except Exception as e:
        if os.environ.get("CNODES_DEBUG"):
            raise
        log(f"ERROR: {type(e).__name__}: {e}")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
