"""Offline packaging, bilingual documentation and receipt regression checks."""
import json
import os
from pathlib import Path
import re
import tempfile

from release_assets import COMMON, DOCS, bundle, require, verify, check_version, package_doc, workspace_version


def check_docs():
    for doc in ["docs/en/ARCHITECTURE.md", "docs/en/RUNBOOK.md", "docs/en/SECURITY.md",
                "README.md", "README.en.md", "ROADMAP.md", "docs/en/ROADMAP.md",
                *(f"docs/{lang}{name}.md" for lang in ("", "en/") for name in DOCS)]:
        path = Path(doc)
        text = path.read_text(encoding="utf-8")
        for link in re.findall(r"\]\(([^)]+)\)", text):
            if link.startswith("https://"):
                continue
            file, _, anchor = link.partition("#")
            dest = (path.parent / file).resolve().relative_to(Path.cwd()).as_posix()
            require(dest in COMMON and Path(dest).is_file(), f"{doc}: {link}")
            if anchor:
                headings = re.findall(r"^#+ (.+)$", Path(dest).read_text(encoding="utf-8"), re.M)
                require(anchor in headings, link)
    for name in ("QUICKSTART", "UPGRADE", "TROUBLESHOOTING"):
        blocks = [re.findall(r"```.*?\n(.*?)```", Path(f"docs/{lang}{name}.md").read_text(encoding="utf-8"), re.S)
                  for lang in ("", "en/")]
        require(blocks[0] and blocks[0] == blocks[1], f"command drift: {name}")


def check_verifier(platform):
    version = workspace_version()
    root = Path.cwd()
    with tempfile.TemporaryDirectory() as tmp:
        try:
            os.chdir(tmp)
            Path("fixture").write_bytes(b"synthetic binary")
            bundle(platform, Path("fixture"), "42", "a"*40, version, root)
            folder = Path("dist")
            receipt = json.loads((folder / "build-manifest.json").read_text())
            receipt.update(accepted=True, gates=dict(ubuntu_2204=True, ubuntu_2404=True,
                                                     live_core=True, state_restored=True))

            def check(record):
                verify(folder, platform, "42", "a"*40, record, version)

            def reject(record):
                try:
                    check(record)
                except (ValueError, FileNotFoundError, KeyError):
                    return
                raise AssertionError("invalid release accepted")

            check(receipt)
            for key, value in dict(accepted=False, commit="b"*40, workflow_run_id="12",
                                   archive_sha256="0"*64, candidate_sha256="0"*64).items():
                reject({**receipt, key: value})
            if platform == "linux":
                reject({**receipt, "gates": {**receipt["gates"], "live_core": False}})
            archive = next(folder.glob("cnodes-*"))
            archive.write_bytes(b"modified")
            reject(receipt)
            archive.unlink()
            reject(receipt)
        finally:
            os.chdir(root)


if __name__ == "__main__":
    check_docs()
    check_version("2.1.0", tag="v2.1.0", output="cnodes 2.1.0")
    for invalid in (lambda: check_version("2.1.0", tag="v2.0.1"),
                    lambda: check_version("2.1.0", output="cnodes 2.0.1"),
                    lambda: package_doc("README.md", b"[bad](missing.md)", COMMON, "a"*40)):
        try:
            invalid()
        except ValueError:
            continue
        raise AssertionError("accepted invalid package")
    for target in ("windows", "linux"):
        check_verifier(target)
    print("Product checks passed")
