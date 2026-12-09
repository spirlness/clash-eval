# -*- coding: utf-8 -*-
"""临时 mihomo 内核：把候选节点装进独立实例做握手/延迟测试。

独立实例使用 temp_core.port 控制、temp_core.mixed_port 混合端口，
与正在使用的 Clash Verge（9097/7897）互不影响。
"""
from __future__ import annotations

import json
import re
import subprocess
import time
import urllib.parse
import urllib.request
from pathlib import Path

from .util import log
from .config import Config
from .net import DIRECT
from .util import dump_yaml

PROXY_ERR_RE = re.compile(r"proxy (\d+):")


def run_config_test(cfg: Config, path: str | Path, data_dir: str | Path | None = None,
                    timeout: int = 180) -> tuple[bool, str]:
    exe = str(cfg.get("clash.exe"))
    workdir = str(data_dir or cfg.path("paths.coretest"))
    r = subprocess.run(
        [exe, "-t", "-d", workdir, "-f", str(path)],
        capture_output=True, text=True, encoding="utf-8", errors="ignore", timeout=timeout,
    )
    out = ((r.stdout or "") + (r.stderr or "")).strip()
    return "test is successful" in out.lower(), out


def build_config(cfg: Config, nodes: list[dict]) -> dict:
    names = [p["name"] for p in nodes]
    return {
        "mixed-port": int(cfg.get("temp_core.mixed_port", 7893)),
        "allow-lan": False,
        "mode": "global",
        "log-level": "warning",
        "external-controller": f"127.0.0.1:{int(cfg.get('temp_core.port', 9099))}",
        "secret": str(cfg.get("temp_core.secret", "x")),
        "proxies": nodes,
        "proxy-groups": [{"name": "GLOBAL", "type": "select", "proxies": names}],
        "rules": ["MATCH,DIRECT"],
    }


def _prune_groups(data: dict, removed: str) -> None:
    groups = data.get("proxy-groups") or []
    for g in groups:
        if isinstance(g.get("proxies"), list) and removed in g["proxies"]:
            g["proxies"] = [x for x in g["proxies"] if x != removed]
    empty = {g["name"] for g in groups if not g.get("proxies")}
    if not empty:
        return
    data["proxy-groups"] = [g for g in groups if g["name"] not in empty]
    for g in data["proxy-groups"]:
        if isinstance(g.get("proxies"), list):
            g["proxies"] = [x for x in g["proxies"] if x not in empty]


def fix_subscription(cfg: Config, data: dict, workdir: str | Path, tag: str = "fix",
                     max_rounds: int = 60) -> tuple[dict, list[str]]:
    """用内核 -t 逐条剔除订阅里内核拒绝的节点。返回（修正后的数据，被剔除名称）。"""
    proxies = data.get("proxies") or []
    dropped: list[str] = []
    path = Path(workdir) / f"check-{tag}.yaml"
    Path(workdir).mkdir(parents=True, exist_ok=True)
    for _ in range(max_rounds):
        dump_yaml(path, data)
        ok, msg = run_config_test(cfg, path, data_dir=cfg.path("paths.coretest"))
        if ok:
            return data, dropped
        m = PROXY_ERR_RE.search(msg)
        if not m:
            raise RuntimeError("配置校验失败且无法定位节点：\n" + msg[-1500:])
        idx = int(m.group(1))
        if idx >= len(proxies):
            raise RuntimeError(f"内核报错索引越界 {idx}/{len(proxies)}：\n" + msg[-800:])
        victim = proxies[idx]
        name = str(victim.get("name", f"#{idx}"))
        dropped.append(name)
        log(f"  剔除内核拒绝节点 {name} ({victim.get('type')} {victim.get('server')}:{victim.get('port')})")
        proxies.pop(idx)
        data["proxies"] = proxies
        _prune_groups(data, name)
    raise RuntimeError("剔除节点超过上限，配置仍有错误")


class TempCore:
    """临时内核实例，带 -t 自动剔除非法节点。"""

    def __init__(self, cfg: Config, nodes: list[dict], tag: str,
                 workdir: str | Path, log_path: str | Path,
                 prepare: bool = True):
        self.cfg = cfg
        self.nodes = list(nodes)
        self.tag = tag
        self.workdir = Path(workdir)
        self.workdir.mkdir(parents=True, exist_ok=True)
        self.path = self.workdir / f"core-{tag}.yaml"
        self.log_path = Path(log_path)
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.port = int(cfg.get("temp_core.port", 9099))
        self.secret = str(cfg.get("temp_core.secret", "x"))
        self.proc: subprocess.Popen | None = None
        self._log_handle = None
        self.dropped: list[str] = []
        if prepare:
            self.prepare()

    def prepare(self) -> None:
        for _ in range(300):
            if not self.nodes:
                raise RuntimeError("没有可用的候选节点")
            dump_yaml(self.path, build_config(self.cfg, self.nodes))
            ok, msg = run_config_test(self.cfg, self.path)
            if ok:
                return
            m = PROXY_ERR_RE.search(msg)
            if not m:
                raise RuntimeError("临时内核配置无效：\n" + msg[-1500:])
            idx = int(m.group(1))
            if idx >= len(self.nodes):
                raise RuntimeError(f"内核报错索引越界 {idx}/{len(self.nodes)}")
            victim = self.nodes.pop(idx)
            self.dropped.append(str(victim.get("name", idx)))
        raise RuntimeError("剔除节点超过上限")

    def start(self) -> "TempCore":
        dump_yaml(self.path, build_config(self.cfg, self.nodes))
        self._log_handle = open(self.log_path, "w", encoding="utf-8")
        flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        self.proc = subprocess.Popen(
            [str(self.cfg.get("clash.exe")), "-d", str(self.cfg.path("paths.coretest")),
             "-f", str(self.path)],
            stdout=self._log_handle, stderr=subprocess.STDOUT, creationflags=flags,
        )
        for _ in range(120):
            time.sleep(0.5)
            if self.proc.poll() is not None:
                break
            try:
                self.api("/version", timeout=2)
                return self
            except Exception:
                pass
        tail = ""
        try:
            tail = self.log_path.read_text(encoding="utf-8", errors="ignore")[-800:]
        except Exception:
            pass
        self.close()
        raise RuntimeError("临时内核启动失败：\n" + tail)

    def api(self, path: str, method: str = "GET", body: dict | None = None,
            timeout: float = 10) -> str:
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}" + path, method=method)
        req.add_header("Authorization", "Bearer " + self.secret)
        data = None
        if body is not None:
            data = json.dumps(body).encode()
            req.add_header("Content-Type", "application/json")
        with DIRECT.open(req, data=data, timeout=timeout) as resp:
            return resp.read().decode()

    def delay(self, name: str, rounds: int = 1, timeout: int = 6000) -> tuple[list[int], int]:
        q = urllib.parse.quote(name, safe="")
        url = "/proxies/" + q + "/delay?timeout=" + str(timeout) + "&url=" + urllib.parse.quote(
            str(self.cfg.get("clash.test_url")), safe="")
        results: list[int] = []
        for _ in range(rounds):
            try:
                results.append(int(json.loads(self.api(url, timeout=timeout / 1000 + 6)).get("delay", -1)))
            except Exception:
                results.append(-1)
        good = [x for x in results if isinstance(x, int) and x > 0]
        return results, (min(good) if good else -1)

    def close(self) -> None:
        if self.proc:
            try:
                self.proc.terminate()
                self.proc.wait(timeout=5)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
            self.proc = None
        if self._log_handle:
            try:
                self._log_handle.close()
            except Exception:
                pass
            self._log_handle = None

    def __enter__(self) -> "TempCore":
        return self

    def __exit__(self, *exc) -> None:
        self.close()

    @classmethod
    def ready(cls, cfg: Config, nodes: list[dict], tag: str, workdir: str | Path,
              log_path: str | Path) -> "TempCore":
        return cls(cfg, nodes, tag, workdir, log_path, prepare=True).start()
