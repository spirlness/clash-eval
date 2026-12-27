"""Build a portable bundle and check the exact archives before promotion."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tarfile
import zipfile

DOCS = ("CLI", "QUICKSTART", "TROUBLESHOOTING", "UPGRADE")
COMMON = {
    "docs/assets/cnodes.svg", "docs/assets/terminal.gif",
    "docs/en/ARCHITECTURE.md", "docs/en/RUNBOOK.md", "docs/en/SECURITY.md",
    "README.md", "README.en.md", "LICENSE", "CHANGELOG.md", "ROADMAP.md",
    "CONTRIBUTING.md", "SECURITY.md", "config/settings.example.yaml",
    "config/sources.txt", "docs/RUNBOOK.md", "docs/SOURCES.md",
    "docs/TESTING.md", "rust/README.md", "docs/ARCHITECTURE.md", "docs/en/ROADMAP.md",
    *(f"docs/{lang}{name}.md" for lang in ("", "en/") for name in DOCS),
}
WINDOWS = {"cnodes.cmd", "start.cmd", "rust/start.ps1"}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def bundle(platform, binary, run, commit):
    windows = platform == "windows"
    files = COMMON | WINDOWS if windows else COMMON
    stage = Path("dist/stage")
    stage.mkdir(parents=True)
    exe = "cnodes.exe" if windows else "cnodes"
    for name in sorted(files):
        src = Path(name)
        require(src.is_file() and not src.is_symlink(), name)
        (stage / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, stage / name)
    shutil.copyfile(binary, stage / exe)
    tag = f"candidate-{run}"
    base = f"dist/cnodes-{tag}-{platform}-x86_64"
    if windows:
        archive = Path(base + ".zip")
        shutil.copyfile(stage / exe, "dist/cnodes.exe")
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as out:
            for name in sorted(files | {exe}):
                out.write(stage / name, name)
    else:
        archive = Path(base + ".tar.gz")
        (stage / exe).chmod(0o755)
        with tarfile.open(archive, "w:gz") as out:
            for name in sorted(files | {exe}):
                file = stage / name
                info = out.gettarinfo(str(file), arcname=name)
                info.mode = 0o755 if name == exe else 0o644
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                with file.open("rb") as stream:
                    out.addfile(info, stream)
    manifest = dict(schema_version=1, commit=commit, tag=tag, workflow_run_id=run,
                    platform=platform, candidate_sha256=digest(stage / exe),
                    archive_sha256=digest(archive))
    Path("dist/build-manifest.json").write_text(json.dumps(manifest, indent=2))
    assets = [archive, Path("dist/cnodes.exe")] if windows else [archive]
    Path("dist/SHA256SUMS.txt").write_text("".join(f"{digest(p)}  {p.name}\n" for p in assets))


def verify(folder, platform, run, commit, receipt):
    windows = platform == "windows"
    manifest = json.loads((folder / "build-manifest.json").read_text(encoding="utf-8-sig"))
    for record in (manifest, receipt):
        require(str(record["workflow_run_id"]) == run and record["commit"] == commit, "identity mismatch")
    require(manifest["platform"] == platform, "platform mismatch")
    require(receipt["accepted"] is True, "not accepted")
    ext = "zip" if windows else "tar.gz"
    archive = folder / f"cnodes-candidate-{run}-{platform}-x86_64.{ext}"
    require(digest(archive) == manifest["archive_sha256"] == receipt["archive_sha256"], "archive mismatch")
    if windows:
        with zipfile.ZipFile(archive) as z:
            require(sorted(z.namelist()) == sorted(COMMON | WINDOWS | {"cnodes.exe"}), "unexpected ZIP member")
            binary = z.read("cnodes.exe")
            require(binary == (folder / "cnodes.exe").read_bytes(), "standalone mismatch")
    else:
        require(receipt["platform"] == "linux", "wrong receipt")
        for gate in ("ubuntu_2204", "ubuntu_2404", "live_core", "state_restored"):
            require(receipt["gates"][gate] is True, gate)
        with tarfile.open(archive, "r:gz") as t:
            require(sorted(t.getnames()) == sorted(COMMON | {"cnodes"}), "unexpected tar member")
            require(all(m.isfile() and not (m.mode & 0o7000) for m in t), "unsafe tar member")
            require(t.getmember("cnodes").mode == 0o755, "missing executable permissions")
            binary = t.extractfile("cnodes").read()
    require(hashlib.sha256(binary).hexdigest() == manifest["candidate_sha256"] == receipt["candidate_sha256"],
            "binary mismatch")


if __name__ == "__main__":
    if sys.argv[1] == "bundle":
        bundle(sys.argv[2], Path(sys.argv[3]), os.environ["GITHUB_RUN_ID"], os.environ["GITHUB_SHA"])
    elif sys.argv[1] == "verify":
        _, _, run, commit = sys.argv
        for platform, folder in (("windows", "dist"), ("linux", "linux")):
            receipt = json.loads(Path(platform + ".json").read_text(encoding="utf-8-sig"))
            verify(Path(folder), platform, run, commit, receipt)
    else:
        raise SystemExit(2)
