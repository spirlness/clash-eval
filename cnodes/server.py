# -*- coding: utf-8 -*-
"""订阅 HTTP 服务：把手机端产物目录发布到局域网。"""
from __future__ import annotations

import functools
import http.server
import socketserver
from pathlib import Path

from .util import log
from .build_phone import lan_ip, sub_url
from .config import Config


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        log("  " + (fmt % args))


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def serve(cfg: Config, args) -> None:
    directory = Path(getattr(args, "dir", None) or cfg.path("paths.output"))
    directory.mkdir(parents=True, exist_ok=True)
    port = int(getattr(args, "port", None) or cfg.get("phone.port", 59192))
    bind = getattr(args, "bind", None) or "0.0.0.0"
    handler = functools.partial(Handler, directory=str(directory))
    with Server((bind, port), handler) as httpd:
        ip = lan_ip(cfg)
        log(f"服务目录：{directory}")
        log(f"订阅地址：{sub_url(cfg)}")
        log(f"二维码页：http://{ip}:{port}/index.html")
        log("Ctrl-C 停止")
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            log("已停止")
