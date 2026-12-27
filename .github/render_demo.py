"""Render the README terminal replay on Windows with Pillow and a local cnodes build."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from PIL import Image, ImageDraw, ImageFont


def capture(exe, root):
    (root / "config").mkdir()
    (root / "config/settings.yaml").write_text("schema_version: 2\n")
    (root / "config/sources.txt").write_text("# offline\n")
    run = root / "data/runs/20261201-1200"
    run.mkdir(parents=True)
    stages = [("fetch", 800), ("pool", 200), ("scan", 7400), ("verify", 3300),
              ("phone", 100), ("pc", 200)]
    summary = dict(version=1, run=run.name, mode="daily", preview=True,
                   status="success", apply=False, pc_applied=False, phone_published=False,
                   started_at="2026-12-01T12:00:00Z", duration_ms=12000,
                   counts=dict(scanned=24, verified=12, https_ok=8),
                   stages=[dict(name=n, status="success", duration_ms=d) for n, d in stages])
    (run / "summary.json").write_text(json.dumps(summary))
    env = {**os.environ, "CNODES_ROOT": str(root), "CNODES_CONFIG": "config/settings.yaml"}
    for args in ("config validate", "maintain --plan --publish none",
                 "history --last 1"):
        out = subprocess.check_output([exe, *args.split()], cwd=root, env=env, encoding="utf8")
        lines = out.strip().splitlines()
        if args.startswith("config"):
            lines = json.dumps(json.loads(out)["data"], indent=2).splitlines()
        if args.startswith("history"):
            lines = [line.partition("] ")[2] for line in lines]
        if any(str(root).lower() in line.lower() or "\\" in line or "://" in line for line in lines):
            raise ValueError("Unexpected path or URL in demo")
        yield "cnodes " + args, lines


def render(scenes):
    frames = []
    delays = []
    fonts = Path(os.environ["WINDIR"]) / "Fonts"
    mono = ImageFont.truetype(str(fonts / "consola.ttf"), 26)
    body = ImageFont.truetype(str(fonts / "msyh.ttc"), 23)
    for i, (cmd, lines) in enumerate(scenes):
        # GitHub uses the first frame as a poster and overlays controls at top right.
        for j in range(len(lines) if i == 0 else 0, len(lines) + 1):
            im = Image.new("RGB", (960, 440), "#0b192c")
            draw = ImageDraw.Draw(im)
            draw.rectangle((0, 0, 960, 62), fill="#152b45")
            draw.text((28, 14), "cnodes   /   OFFLINE DEMO", "#64d9ff", mono)
            draw.text((452, 14), f"0{i+1} / 03", "#afc5d9", mono)
            draw.text((28, 83), "> " + cmd, "#62edbd", mono)
            for k, line in enumerate(lines[:j]):
                if draw.textlength(line, font=body) > 905 or k >= 7:
                    raise ValueError("Unexpected output width or height")
                draw.text((30, 145 + k * 38), line, "#e9f2ff", body)
            frames.append(im)
            delays.append((5200 if i < 2 else 6000) if j == len(lines) else (850 if j == 0 else 220))
    frames[0].save("docs/assets/terminal.gif", save_all=True, append_images=frames[1:],
                   duration=delays, loop=0, optimize=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        data = list(capture(Path(sys.argv[1]).resolve(), Path(tmp)))
        print(data)
        render(data)
