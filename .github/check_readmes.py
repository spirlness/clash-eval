"""Read-only README checks. Never execute a command supplied by Markdown."""
import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
from urllib.request import urlopen

from release_assets import require

MERMAID = "11.17.2"
INTEGRITY = "V6K3C8EBdEsPFZXSKMJe6ppQOENxuHARr9GvHX4hh47lAbhMRD9qf4oEK7LoaRQxULMa80/qt5gHO73aCleBBg=="
SETUP = ["init --dry-run", "init", "config validate --config config/settings.yaml",
         "maintain --plan --json --publish none"]


def contract():
    docs = [Path(name).read_text(encoding="utf8") for name in ("README.md", "README.en.md")]
    pairs = [re.findall(r"^```(\w+)\n(.*?)^```$", doc, re.M | re.S) for doc in docs]
    common = [[b for b in blocks if b[0] != "mermaid"] for blocks in pairs]
    require(common[0] == common[1], "README examples differ")
    blocks = dict(common[0])
    for lang, prefix in (("powershell", ".\\cnodes.cmd "), ("bash", "./rust/target/release/cnodes ")):
        require(blocks[lang].splitlines() == [prefix + s for s in SETUP], f"{lang} setup drift")
    commands = [re.findall(r"^- `([^`]+)` ·", doc, re.M) for doc in docs]
    require(commands[0] == commands[1] and len(commands[0]) >= 6, "daily command drift")
    graphs = []
    for doc, items in zip(docs, pairs):
        [graph] = [value for lang, value in items if lang == "mermaid"]
        require(graph.startswith("flowchart TD\n"), "expected top-down flow")
        graphs.append(graph)
        for asset in ("cnodes.svg", "terminal.gif"):
            require(f"docs/assets/{asset}" in doc, f"missing {asset}")
    shapes = [re.sub(r'\["[^"\n]+"\]|\|[^|\n]+\|', '', g) for g in graphs]
    require(shapes[0] == shapes[1] and shapes[0].count("-->") == 9, "diagram drift")
    example = json.loads(blocks["json"])["data"]
    require(example.get("writes_pc") is False and example.get("publishes_phone") is False
            and example.get("conflicts") == [], "unsafe example")
    return graphs, example, commands[0]


def check_binary(exe, example, commands):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "config").mkdir()
        (root / "config/settings.yaml").write_text("schema_version: 2\n")
        (root / "config/sources.txt").write_text("# offline\n")
        env = {**os.environ, "CNODES_ROOT": tmp, "CNODES_CONFIG": str(root / "config/settings.yaml")}

        def run(*args):
            return subprocess.check_output([exe, *args], cwd=root, env=env, encoding="utf8", timeout=20)

        for name in ("doctor", "maintain", "history", "status", "init", "config", "serve"):
            help_text = run(name, "--help")
            for line in commands + SETUP + ["serve --bind 127.0.0.1"]:
                if line.split()[0] == name:
                    for flag in re.findall(r"--[\w-]+", line):
                        require(flag in help_text.split(), f"{name} missing {flag}")
        require(all(c.split()[0] in {"doctor", "maintain", "history", "status"} for c in commands),
                "unrecognized daily command")
        run(*SETUP[2].split())
        plan = json.loads(run(*SETUP[3].split()))["data"]
        require(all(k in plan and plan[k] == v for k, v in example.items()), "plan JSON drift")
        require(not (root / "data").exists(), "plan created data")


def render(graphs):
    from playwright.sync_api import sync_playwright

    url = f"https://registry.npmjs.org/mermaid/-/mermaid-{MERMAID}.tgz"
    with urlopen(url, timeout=45) as resp:
        archive = resp.read()
    require(hashlib.sha512(archive).digest() == base64.b64decode(INTEGRITY), "Mermaid digest")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        script = tar.extractfile("package/dist/mermaid.min.js").read().decode()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome")
        page = browser.new_page()
        page.route("**/*", lambda route: route.abort())
        page.add_script_tag(content=script)
        page.evaluate("mermaid.initialize({startOnLoad:false, securityLevel:'strict', theme:'neutral'})")
        for i, graph in enumerate(graphs):
            page.evaluate("""async ([i, source]) => {
                const {svg} = await mermaid.render('diagram' + i, source);
                document.body.innerHTML = svg;
            }""", [i, graph])
            for width in (1366, 614, 390):
                page.set_viewport_size({"width": width, "height": 820})
                ok = page.evaluate("""() => {
                    const svg = document.querySelector('svg');
                    const nodes = [...svg.querySelectorAll('g.node')].map(n => n.getBoundingClientRect());
                    const box = svg.getBoundingClientRect();
                    return nodes.length === 10 && box.width > 0 && box.right <= innerWidth &&
                        nodes.every((r,i) => r.width > 0 && r.height > 0 &&
                            r.left >= box.left - 1 && r.right <= box.right + 1 &&
                            r.top >= box.top - 1 && r.bottom <= box.bottom + 1 &&
                            nodes.slice(i+1).every(b => r.right <= b.left || r.left >= b.right ||
                                r.bottom <= b.top || r.top >= b.bottom));
                }""")
                require(ok, f"diagram {i} clipped or overlapping at {width}px")
        browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--render", action="store_true")
    args = parser.parse_args()
    graphs, example, commands = contract()
    if args.binary:
        check_binary(args.binary.resolve(), example, commands)
    if args.render:
        render(graphs)
    print("README checks passed")
