"""Makes the installer from programs that are already compiled. Needs Inno Setup 6.7 or later.

    cargo build --release --locked --target x86_64-pc-windows-gnu -p clip-engine -p clip-ui -p clip-media --bins
    python installer/build.py

The installer goes in target/installer. On Linux, Inno Setup runs with Wine: ISCC="wine /path/to/ISCC.exe".
"""

import json
import os
import pathlib
import re
import shlex
import shutil
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-gnu"
PACKAGES = ["clip-engine", "clip-ui", "clip-media"]
SOURCE = "https://github.com/Gabrielhulk10/rustclip"


def first(pattern, path):
    return re.search(pattern, (ROOT / path).read_text(encoding="utf-8"), re.M).group(1)


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout


def third_party():
    """The licences ask that their text goes with the program."""
    metadata = json.loads(run("cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", TARGET))
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] in PACKAGES]
    seen = set()
    while todo:
        package = todo.pop()
        if package not in seen:
            seen.add(package)
            # Only what ends up in the programs, not what builds or tests them.
            todo += [d["pkg"] for d in nodes[package]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    out = ["Libraries inside this program, with their licences.\n"]
    for package in sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: (p["name"], p["version"])):
        out.append("=" * 80)
        out.append(f"{package['name']} {package['version']}\n{package['license'] or 'see below'}")
        out.append(package["repository"] or f"https://crates.io/crates/{package['name']}")
        folder = pathlib.Path(package["manifest_path"]).parent
        for file in sorted(folder.iterdir()):
            if file.is_file() and re.match(r"(licen[cs]e|copying|notice|copyright)", file.name, re.I):
                out.append(f"\n--- {file.name}\n{file.read_text(encoding='utf-8', errors='replace').strip()}")
        out.append("")
    return "\n".join(out)


def compiler():
    if "ISCC" in os.environ:
        return shlex.split(os.environ["ISCC"])
    found = shutil.which("iscc")
    return [found or r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"]


def main():
    output = ROOT / "target" / "installer"
    output.mkdir(parents=True, exist_ok=True)
    (output / "THIRD-PARTY.txt").write_text(third_party(), encoding="utf-8")
    commit = run("git", "rev-parse", "HEAD").strip()
    (output / "SOURCE.txt").write_text(f"Source code of this version:\n{SOURCE}/tree/{commit}\n", encoding="utf-8")
    defines = {
        # The only place with the name is clip-shared.
        "AppName": first(r'^pub const APP_NAME: &str = "(.+)";', "crates/clip-shared/src/lib.rs"),
        "AppVersion": first(r'^version = "(.+)"', "Cargo.toml"),
        "Source": SOURCE,
        # Relative to setup.iss, so that they are right under Wine too.
        "Programs": rf"..\target\{TARGET}\release",
        "Output": r"..\target\installer",
    }
    command = compiler() + ["/Qp"] + [f"/D{k}={v}" for k, v in defines.items()] + ["setup.iss"]
    subprocess.run(command, cwd=ROOT / "installer", check=True)


main()
