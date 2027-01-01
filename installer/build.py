"""Makes the installer from programs that are already compiled. Needs Inno Setup 6.7 or later.

    cargo build --release --locked --target x86_64-pc-windows-gnu -p clip-engine -p clip-ui -p clip-media -p clip-online -p clip-update --bins
    python installer/build.py

The installer goes in target/installer. On Linux, Inno Setup runs with Wine: ISCC="wine /path/to/ISCC.exe".
"""

import json
import os
import pathlib
import re
import shlex
import shutil
import struct
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-pc-windows-gnu"
PACKAGES = ["clip-engine", "clip-ui", "clip-media", "clip-online", "clip-update"]
PROGRAMS = ["clip-engine.exe", "clip-ui.exe", "clip-export.exe", "clip-upload.exe", "clip-update.exe"]
SOURCE = "https://github.com/Gabrielhulk10/rustclip"


def first(pattern, path):
    return re.search(pattern, (ROOT / path).read_text(encoding="utf-8"), re.M).group(1)


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True, encoding="utf-8").stdout


def third_party():
    """The licences ask that their text goes with the programs."""
    tree = ["cargo", "tree", "--locked", "--target", TARGET, "--edges", "normal,no-proc-macro", "--prefix", "none"]
    used = {tuple(line.split()[:2]) for line in run(*tree, *(f"--package={p}" for p in PACKAGES)).splitlines() if line}
    metadata = json.loads(run("cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", TARGET))
    out = ["Libraries inside these programs, with their licences.\n"]
    texts = {}
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        name = f"{package['name']} {package['version']}"
        if not package["source"] or (package["name"], "v" + package["version"]) not in used:
            continue
        address = package["repository"] or f"https://crates.io/crates/{package['name']}"
        out.append(f"{name}: {package['license'] or 'see below'}, {address}")
        for file in sorted(pathlib.Path(package["manifest_path"]).parent.iterdir()):
            if file.is_file() and re.match(r"(un)?(licen[cs]e|copying|notice|copyright)", file.name, re.I):
                text = file.read_text(encoding="utf-8", errors="replace").strip()
                texts.setdefault(text, []).append(name)
    for text, names in texts.items():
        out.append(f"\n{'=' * 80}\n{', '.join(names)}\n{'-' * 80}\n{text}")
    return "\n".join(out) + "\n"


def check_moves(program):
    """Windows loads programs at a random address. GNU ld before 2.44 breaks the thread-local storage that Rust uses since
    1.101: it lists it among the addresses to correct, as 32-bit ones, which no good 64-bit program has. Such a program
    crashes at once on a real PC, and works under Wine."""
    data = program.read_bytes()
    bad = SystemExit(f"{program.name} would crash on Windows: use binutils 2.44 or later, or Rust 1.97")
    header = struct.unpack_from("<I", data, 60)[0]
    sections = header + 24 + struct.unpack_from("<H", data, header + 20)[0]
    # Programs made by Rust 1.97 do not use that storage at all: these are the signs of one that does.
    for i in range(struct.unpack_from("<H", data, header + 6)[0]):
        name, size = struct.unpack_from("<8sI", data, sections + 40 * i)
        if name.rstrip(b"\0") == b".tls" and size != 0x10:
            raise bad
    if re.search(rb"\x65[\x48\x4c]\x8b[\x04\x0c\x14\x1c\x24\x2c\x34\x3c]\x25\x58\0\0\0", data):
        raise bad
    at, size = struct.unpack_from("<II", data, header + 24 + 112 + 5 * 8)
    for i in range(struct.unpack_from("<H", data, header + 6)[0]):
        length, address, _, start = struct.unpack_from("<IIII", data, sections + 40 * i + 8)
        if address <= at < address + length:
            at += start - address
            break
    end = at + size
    while at < end:
        block = struct.unpack_from("<I", data, at + 4)[0]
        kinds = {entry >> 12 for entry in struct.unpack_from(f"<{(block - 8) // 2}H", data, at + 8)}
        if not kinds <= {0, 10}:
            raise bad
        at += block


def compiler():
    if "ISCC" in os.environ:
        return shlex.split(os.environ["ISCC"])
    found = shutil.which("iscc")
    return [found or r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"]


def main():
    output = ROOT / "target" / "installer"
    for program in PROGRAMS:
        check_moves(ROOT / "target" / TARGET / "release" / program)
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


if __name__ == "__main__":
    main()
