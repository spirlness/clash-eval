"""Build a portable bundle and check the exact archives before promotion."""
import hashlib
import json
import os
from pathlib import Path
import posixpath
import re
import subprocess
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


def workspace_version():
    metadata = subprocess.check_output([
        "cargo", "metadata", "--locked", "--no-deps", "--format-version", "1",
        "--manifest-path", str(Path(__file__).resolve().parents[1] / "rust/Cargo.toml"),
    ])
    versions = {pkg["version"] for pkg in json.loads(metadata)["packages"]}
    require(len(versions) == 1, "workspace version drift")
    return versions.pop()


def check_version(version, *, tag=None, output=None):
    if tag is not None:
        require(tag == f"v{version}", "tag differs from Cargo version")
    if output is not None:
        require(output.strip() == f"cnodes {version}", "binary differs from Cargo version")


LINK = re.compile(r"\]\(([^)\s]+)\)")


def package_doc(name, data, files, commit, *, source=None):
    def resolve(match):
        link = match[1]
        if link.startswith(("https://", "http://", "mailto:", "#")):
            return match[0]
        target, sep, fragment = link.partition("#")
        path = posixpath.normpath(posixpath.join(posixpath.dirname(name), target))
        if path in files:
            return match[0]
        require(source is not None and not path.startswith(("/", "../")) and (source / path).is_file(),
                f"{name}: missing archive link {link}")
        return f"](https://github.com/spirlness/clash-eval/blob/{commit}/{path}{sep}{fragment})"

    return LINK.sub(resolve, data.decode("utf-8")).encode("utf-8")


def check_links(archive, windows, commit):
    if windows:
        with zipfile.ZipFile(archive) as z:
            files = set(z.namelist())
            for name in files:
                if name.endswith(".md"):
                    package_doc(name, z.read(name), files, commit)
    else:
        with tarfile.open(archive, "r:gz") as t:
            files = set(t.getnames())
            for name in files:
                if name.endswith(".md"):
                    package_doc(name, t.extractfile(name).read(), files, commit)


def bundle(platform, binary, run, commit, version, source=Path(".")):
    windows = platform == "windows"
    files = COMMON | WINDOWS if windows else COMMON
    stage = Path("dist/stage")
    stage.mkdir(parents=True)
    exe = "cnodes.exe" if windows else "cnodes"
    for name in sorted(files):
        src = source / name
        require(src.is_file() and not src.is_symlink(), name)
        (stage / name).parent.mkdir(parents=True, exist_ok=True)
        if name.endswith(".md"):
            (stage / name).write_bytes(package_doc(name, src.read_bytes(), files, commit, source=source))
        else:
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
    check_links(archive, windows, commit)
    manifest = dict(schema_version=1, version=version, commit=commit, tag=tag, workflow_run_id=run,
                    platform=platform, candidate_sha256=digest(stage / exe),
                    archive_sha256=digest(archive))
    Path("dist/build-manifest.json").write_text(json.dumps(manifest, indent=2))
    assets = [archive, Path("dist/cnodes.exe")] if windows else [archive]
    Path("dist/SHA256SUMS.txt").write_text("".join(f"{digest(p)}  {p.name}\n" for p in assets))


def verify(folder, platform, run, commit, receipt, version):
    windows = platform == "windows"
    manifest = json.loads((folder / "build-manifest.json").read_text(encoding="utf-8-sig"))
    require(manifest["version"] == version, "wrong manifest version")
    for record in (manifest, receipt):
        require(str(record["workflow_run_id"]) == run and record["commit"] == commit, "identity mismatch")
    require(manifest["platform"] == platform, "platform mismatch")
    require(receipt["accepted"] is True, "not accepted")
    ext = "zip" if windows else "tar.gz"
    archive = folder / f"cnodes-candidate-{run}-{platform}-x86_64.{ext}"
    require(digest(archive) == manifest["archive_sha256"] == receipt["archive_sha256"], "archive mismatch")
    check_links(archive, windows, commit)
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
    version = workspace_version()
    if sys.argv[1] == "bundle":
        check_version(version, output=subprocess.check_output(
            [str(Path(sys.argv[3]).resolve()), "--version"], text=True))
        bundle(sys.argv[2], Path(sys.argv[3]), os.environ["GITHUB_RUN_ID"], os.environ["GITHUB_SHA"], version)
    elif sys.argv[1] == "verify":
        _, _, run, commit, tag = sys.argv
        check_version(version, tag=tag)
        for platform, folder in (("windows", "dist"), ("linux", "linux")):
            receipt = json.loads(Path(platform + ".json").read_text(encoding="utf-8-sig"))
            verify(Path(folder), platform, run, commit, receipt, version)
    else:
        raise SystemExit(2)
