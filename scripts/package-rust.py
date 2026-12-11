"""Stage a compiled Eirene executable in the reference installer's archive format."""

import argparse
import hashlib
import io
from pathlib import Path
import plistlib
import re
import stat
import struct
import tarfile
import tempfile
import zipfile

TARGETS = (
    "Linux-amd64",
    "Linux-arm64",
    "Linux-musl-amd64",
    "Linux-musl-arm64",
    "MacOS-silicon",
    "MacOS-intel",
    "Windows-amd64",
    "Windows-arm64",
)
FONT_LICENSE = Path(__file__).resolve().parents[1] / "assets/fonts/JetBrainsMono-OFL.txt"
MAC_ICON = Path(__file__).resolve().parents[1] / "assets/icons/Eirene.icns"
MAC_CONTENTS = "Eirene.app/Contents"
MAC_LAUNCHER = b'#!/bin/sh\nexec /usr/bin/open -a Terminal "$(/usr/bin/dirname "$0")/../Resources/Eirene.command"\n'
MAC_TERMINAL = b'#!/bin/sh\nexec "$(/usr/bin/dirname "$0")/eirene"\n'


def mac_members(version: str) -> dict[str, tuple[bytes, int]]:
    return {
        f"{MAC_CONTENTS}/Info.plist": (plistlib.dumps({
            "CFBundleIdentifier": "com.eirene.terminal",
            "CFBundleName": "Eirene",
            "CFBundleExecutable": "Eirene",
            "CFBundlePackageType": "APPL",
            "CFBundleIconFile": "Eirene.icns",
            "CFBundleShortVersionString": version.split("-", 1)[0].split("+", 1)[0],
            "CFBundleVersion": version.split("-", 1)[0].split("+", 1)[0],
        }), 0o644),
        f"{MAC_CONTENTS}/MacOS/Eirene": (MAC_LAUNCHER, 0o755),
        f"{MAC_CONTENTS}/Resources/Eirene.command": (MAC_TERMINAL, 0o755),
        f"{MAC_CONTENTS}/Resources/Eirene.icns": (MAC_ICON.read_bytes(), 0o644),
    }


def tar_bytes(bundle: tarfile.TarFile, name: str, data: bytes, mode: int) -> None:
    member = tarfile.TarInfo(name)
    member.size = len(data)
    member.mode = mode
    bundle.addfile(member, io.BytesIO(data))



def asset_name(target: str, version: str) -> str:
    extension = "zip" if target.startswith("Windows-") else "tar.gz"
    return f"eirene-{target}-{version}.{extension}"


def checksum(path: Path) -> str:
    with path.open("rb") as data:
        return f"{hashlib.file_digest(data, 'sha256').hexdigest()}  {path.name}\n"


def manifest(output: Path, version: str) -> Path:
    assets = [output / asset_name(target, version) for target in TARGETS]
    assets.extend([output / "install.sh", output / "install.ps1"])
    for asset in assets:
        if not asset.is_file() or not asset.stat().st_size:
            raise ValueError(f"missing or empty release asset: {asset.name}")
    for target, asset in zip(TARGETS, assets[:len(TARGETS)], strict=True):
        verify_archive(asset, target)
    contents = "".join(checksum(asset) for asset in assets)
    destination = output / "SHA256SUMS"
    with tempfile.TemporaryDirectory(dir=output) as temp:
        staged = Path(temp) / destination.name
        staged.write_text(contents, encoding="ascii", newline="\n")
        staged.replace(destination)
    return destination


def linux_loader_matches(source, header: bytes, target: str) -> bool:
    """Check PT_INTERP when present. Static ELF headers do not identify their libc."""
    table, = struct.unpack_from("<Q", header, 32)
    entry_size, count = struct.unpack_from("<HH", header, 54)
    size = source.seek(0, 2)
    if not count or table < 64 or entry_size != 56 or table + entry_size * count > size:
        return False
    source.seek(table)
    for _ in range(count):
        entry = source.read(entry_size)
        if len(entry) != entry_size:
            return False
        kind, = struct.unpack_from("<I", entry)
        if kind != 3:  # PT_INTERP
            continue
        offset, = struct.unpack_from("<Q", entry, 8)
        length, = struct.unpack_from("<Q", entry, 32)
        if not 2 <= length <= 4096 or offset + length > size:
            return False
        source.seek(offset)
        raw = source.read(length)
        if not raw.endswith(b"\0") or b"\0" in raw[:-1]:
            return False
        loader = raw[:-1].rsplit(b"/", 1)[-1]
        if "-musl-" in target:
            return loader.startswith(b"ld-musl-")
        return loader.startswith((b"ld-linux-", b"ld-linux."))
    return True


def matches_target(binary: Path, target: str) -> bool:
    with binary.open("rb") as source:
        return executable_matches(source, target)


def executable_matches(source, target: str) -> bool:
    header = source.read(64)
    if len(header) < 64:
        return False
    if target.startswith("Linux"):
        machine = 183 if target.endswith("arm64") else 62
        kind, actual = struct.unpack_from("<HH", header, 16)
        return (header[:7] == b"\x7fELF\x02\x01\x01" and kind in (2, 3) and actual == machine
                and linux_loader_matches(source, header, target))
    if target.startswith("MacOS-"):
        magic, cpu, _, kind = struct.unpack_from("<IIII", header)
        return magic == 0xFEEDFACF and cpu == (0x0100000C if target == "MacOS-silicon" else 0x01000007) and kind == 2
    if target.startswith("Windows-") and header.startswith(b"MZ"):
        offset, = struct.unpack_from("<I", header, 60)
        if offset < 64:
            return False
        source.seek(offset)
        pe = source.read(26)
        if len(pe) != 26 or pe[:4] != b"PE\0\0":
            return False
        machine, = struct.unpack_from("<H", pe, 4)
        optional_size, flags, magic = struct.unpack_from("<HHH", pe, 20)
        executable = flags & 0x0002 and not flags & 0x2000
        return machine == (0xAA64 if target == "Windows-arm64" else 0x8664) and optional_size >= 2 and magic == 0x020B and bool(executable)
    return False

def verify_archive(path: Path, target: str) -> None:
    try:
        if target.startswith("Windows-"):
            with zipfile.ZipFile(path) as bundle:
                members = bundle.infolist()
                if len(members) == 1:
                    member = members[0]
                    kind = stat.S_IFMT(member.external_attr >> 16)
                    if member.filename == "eirene.exe" and kind in (0, stat.S_IFREG):
                        with bundle.open(member) as source:
                            if executable_matches(source, target) and bundle.testzip() is None:
                                return
        else:
            with tarfile.open(path, "r:gz") as bundle:
                members = bundle.getmembers()
                expected = {"eirene", FONT_LICENSE.name}
                if target.startswith("MacOS-"):
                    expected.update(mac_members("0.0.0"))
                    expected.add(f"{MAC_CONTENTS}/Resources/eirene")
                if len(members) == len(expected) and {member.name for member in members} == expected:
                    if not all(member.isfile() for member in members):
                        raise ValueError(f"release includes a non-regular archive member: {path.name}")
                    executables = ["eirene"]
                    if target.startswith("MacOS-"):
                        executables.append(f"{MAC_CONTENTS}/Resources/eirene")
                        for name, (data, mode) in mac_members("0.0.0").items():
                            member = bundle.getmember(name)
                            with bundle.extractfile(member) as source:
                                if member.mode != mode or (not name.endswith("Info.plist") and source.read() != data):
                                    raise ValueError(f"invalid macOS bundle member: {name}")
                                if name.endswith("Info.plist"):
                                    info = plistlib.load(source)
                                    if info.get("CFBundleIconFile") != "Eirene.icns" or info.get("CFBundleExecutable") != "Eirene":
                                        raise ValueError("invalid macOS bundle metadata")
                    for name in executables:
                        member = bundle.getmember(name)
                        with bundle.extractfile(member) as source:
                            if not member.mode & 0o111 or not executable_matches(source, target):
                                break
                    else:
                        return
    except (tarfile.TarError, zipfile.BadZipFile, EOFError) as error:
        raise ValueError(f"invalid release archive {path.name}: {error}") from error
    raise ValueError(f"invalid executable in release archive: {path.name}")


def archive(binary: Path, target: str, version: str, output: Path) -> Path:
    windows = target.startswith("Windows-")
    executable = "eirene.exe" if windows else "eirene"
    if not binary.is_file() or binary.name != executable:
        raise ValueError(f"expected an executable file named {executable}")

    if not matches_target(binary, target):
        raise ValueError(f"{binary.name} does not match the executable format, architecture, or loader for {target}")

    filename = asset_name(target, version)
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        staged = Path(temp) / filename
        if windows:
            with zipfile.ZipFile(staged, "w", zipfile.ZIP_DEFLATED) as bundle:
                bundle.write(binary, executable)
        else:
            with tarfile.open(staged, "w:gz") as bundle, binary.open("rb") as source:
                member = tarfile.TarInfo(executable)
                member.size = binary.stat().st_size
                member.mode = 0o755
                bundle.addfile(member, source)
                bundle.add(FONT_LICENSE, arcname=FONT_LICENSE.name)
                if target.startswith("MacOS-"):
                    for name, (data, mode) in mac_members(version).items():
                        tar_bytes(bundle, name, data, mode)
                    source.seek(0)
                    member.name = f"{MAC_CONTENTS}/Resources/eirene"
                    bundle.addfile(member, source)
        verify_archive(staged, target)
        sidecar = Path(temp) / f"{filename}.sha256"
        sidecar.write_text(checksum(staged), encoding="ascii", newline="\n")
        staged.replace(output / filename)
        sidecar.replace(output / sidecar.name)
    return output / filename


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?")
    parser.add_argument("--manifest", action="store_true", help="hash all release archives and installers")
    parser.add_argument("--target", choices=TARGETS)
    parser.add_argument("--version", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9][0-9A-Za-z.+-]*", args.version):
        parser.error("--version must be a version string without a leading v")
    if args.manifest:
        if args.binary is not None or args.target is not None:
            parser.error("--manifest accepts neither a binary nor --target")
    elif args.binary is None or args.target is None:
        parser.error("packaging requires a binary and --target")
    try:
        result = (manifest(args.output, args.version) if args.manifest
                  else archive(args.binary, args.target, args.version, args.output))
        print(result)
    except (OSError, ValueError) as error:
        parser.exit(1, f"package-rust: {error}\n")
