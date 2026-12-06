#!/usr/bin/env python3
"""Trim yt-dlp to YouTube + Generic extractors as a zipapp (.pyz) and slim Windows python-embed."""

from __future__ import annotations

import argparse
import ast
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

CORE_EXTRACTOR_FILES = {
    "__init__.py",
    "extractors.py",
    "_extractors.py",
    "common.py",
    "generic.py",
}

EXTRACTORS_TO_KEEP_IN_REGISTRY = {
    "youtube",
    "generic",
    "commonmistakes",
    "commonprotocols",
}

PYTHON_EMBED_REMOVE_TOP_NAMES = {
    "tkinter",
    "idlelib",
    "ensurepip",
    "test",
    "turtledemo",
    "pydoc_data",
    "venv",
    "lib2to3",
    "pythonw.exe",
    "_tkinter.pyd",
}

PYTHON_EMBED_REMOVE_PREFIXES = ("tcl", "tk")

STDLIB_ZIP_SKIP_PREFIXES = (
    "tkinter/",
    "idlelib/",
    "ensurepip/",
    "test/",
    "unittest/",
    "turtledemo/",
    "pydoc_data/",
    "venv/",
    "lib2to3/",
    "distutils/",
    "xmlrpc/",
    "curses/",
    "dbm/",
    "turtle.py",
)


def _extract_yt_dlp_tree(archive_path: Path, staging_dir: Path) -> Path:
    if not archive_path.is_file():
        raise FileNotFoundError(f"yt-dlp archive not found: {archive_path}")

    lower = archive_path.name.lower()
    if lower.endswith((".tar.gz", ".tgz")):
        with tarfile.open(archive_path, "r:gz") as tf:
            members = [
                m
                for m in tf.getmembers()
                if "/yt_dlp/" in f"/{m.name}" or m.name.startswith("yt_dlp/")
            ]
            for m in members:
                parts = Path(m.name).parts
                idx = parts.index("yt_dlp")
                rel = Path(*parts[idx:])
                if rel.parts and ".." in rel.parts:
                    continue
                target = staging_dir / rel
                if m.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                elif m.isfile():
                    target.parent.mkdir(parents=True, exist_ok=True)
                    src = tf.extractfile(m)
                    if src is not None:
                        with src, open(target, "wb") as dst:
                            shutil.copyfileobj(src, dst)
    elif lower.endswith((".whl", ".zip", ".pyz")):
        with zipfile.ZipFile(archive_path, "r") as zf:
            for info in zf.infolist():
                if info.is_dir():
                    continue
                norm = info.filename.replace("\\", "/")
                if norm.startswith("yt_dlp/"):
                    target = staging_dir / norm
                    target.parent.mkdir(parents=True, exist_ok=True)
                    with zf.open(info, "r") as src, open(target, "wb") as dst:
                        shutil.copyfileobj(src, dst)
    else:
        raise ValueError(f"Unsupported archive format: {archive_path}")

    yt_dlp_dir = staging_dir / "yt_dlp"
    if not (yt_dlp_dir / "extractor").is_dir():
        raise RuntimeError(f"Extracted archive did not contain yt_dlp/extractor: {archive_path}")
    return yt_dlp_dir


def _extract_ejs_wheel(wheel_path: Path, staging_dir: Path) -> None:
    if not wheel_path.is_file():
        raise FileNotFoundError(f"yt-dlp-ejs wheel not found: {wheel_path}")
    with zipfile.ZipFile(wheel_path, "r") as zf:
        for info in zf.infolist():
            if info.is_dir():
                continue
            norm = info.filename.replace("\\", "/")
            if norm.startswith("yt_dlp_ejs/"):
                target = staging_dir / norm
                target.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, open(target, "wb") as dst:
                    shutil.copyfileobj(src, dst)


def _resolve_extractor_module_candidates(
    py_file: Path, yt_dlp_dir: Path
) -> set[str]:
    """Return top-level module names under `yt_dlp.extractor.<name>` imported by `py_file`."""
    rel = py_file.relative_to(yt_dlp_dir)
    pkg_parts = ["yt_dlp", *rel.parent.parts]
    text = py_file.read_text(encoding="utf-8", errors="replace")
    try:
        tree = ast.parse(text, filename=str(py_file))
    except SyntaxError:
        return set()

    found: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                parts = alias.name.split(".")
                if len(parts) >= 3 and parts[0] == "yt_dlp" and parts[1] == "extractor":
                    found.add(parts[2])
        elif isinstance(node, ast.ImportFrom):
            if node.level == 0:
                if not node.module:
                    continue
                parts = node.module.split(".")
                if len(parts) >= 3 and parts[0] == "yt_dlp" and parts[1] == "extractor":
                    found.add(parts[2])
                elif node.module == "yt_dlp.extractor":
                    for alias in node.names:
                        if alias.name != "*":
                            found.add(alias.name.split(".")[0])
            else:
                up = node.level - 1
                if up > len(pkg_parts):
                    continue
                base = pkg_parts[: len(pkg_parts) - up]
                target_parts = [*base, *(node.module.split(".") if node.module else [])]
                if len(target_parts) >= 3 and target_parts[:2] == ["yt_dlp", "extractor"]:
                    found.add(target_parts[2])
                elif target_parts == ["yt_dlp", "extractor"]:
                    for alias in node.names:
                        if alias.name != "*":
                            found.add(alias.name.split(".")[0])
    return found


def _module_to_paths(extractor_dir: Path, mod_name: str) -> list[Path]:
    paths: list[Path] = []
    file_cand = extractor_dir / f"{mod_name}.py"
    if file_cand.is_file():
        paths.append(file_cand)
    pkg_cand = extractor_dir / mod_name
    if pkg_cand.is_dir():
        paths.extend(p for p in pkg_cand.rglob("*.py") if p.is_file())
    return paths


def _trim_extractors(yt_dlp_dir: Path) -> tuple[int, int]:
    extractor_dir = yt_dlp_dir / "extractor"
    lazy_file = extractor_dir / "lazy_extractors.py"
    if lazy_file.exists():
        lazy_file.unlink()

    kept_files: set[Path] = set()
    queue: list[Path] = []

    def add_path(p: Path) -> None:
        if p.is_file() and p not in kept_files:
            kept_files.add(p)
            queue.append(p)

    for name in CORE_EXTRACTOR_FILES:
        add_path(extractor_dir / name)

    youtube_dir = extractor_dir / "youtube"
    if not youtube_dir.is_dir():
        raise RuntimeError(f"Expected youtube extractor package at {youtube_dir}")
    for p in youtube_dir.rglob("*.py"):
        add_path(p)

    for p in yt_dlp_dir.rglob("*.py"):
        if extractor_dir in p.parents or p.parent == extractor_dir:
            continue
        for mod_name in _resolve_extractor_module_candidates(p, yt_dlp_dir):
            for target in _module_to_paths(extractor_dir, mod_name):
                add_path(target)

    while queue:
        cur = queue.pop()
        if cur.name == "_extractors.py":
            continue
        for mod_name in _resolve_extractor_module_candidates(cur, yt_dlp_dir):
            for target in _module_to_paths(extractor_dir, mod_name):
                add_path(target)

    kept_top_names = {
        p.relative_to(extractor_dir).parts[0].removesuffix(".py")
        for p in kept_files
    }
    _rewrite_extractors_registry(extractor_dir / "_extractors.py", kept_top_names)

    removed_count = 0
    for item in list(extractor_dir.iterdir()):
        if item.name == "__pycache__":
            shutil.rmtree(item, ignore_errors=True)
            continue
        if item.is_file():
            if item not in kept_files:
                item.unlink()
                removed_count += 1
        elif item.is_dir():
            if not any(item in p.parents for p in kept_files):
                shutil.rmtree(item)
                removed_count += 1

    return len(kept_files), removed_count


def _rewrite_extractors_registry(registry_path: Path, kept_top_names: set[str]) -> None:
    src = registry_path.read_text(encoding="utf-8")
    tree = ast.parse(src, filename=str(registry_path))
    lines = ["# flake8: noqa: F401", "# Trimmed by Lumina Audio trim_yt_dlp.py"]

    for node in tree.body:
        if isinstance(node, ast.ImportFrom) and node.level == 1 and node.module:
            top_mod = node.module.split(".")[0]
            if top_mod in EXTRACTORS_TO_KEEP_IN_REGISTRY and top_mod in kept_top_names:
                segment = ast.get_source_segment(src, node)
                if segment:
                    lines.append(segment)

    registry_path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _write_zipapp(staging_dir: Path, output_pyz: Path) -> None:
    main_py = staging_dir / "__main__.py"
    main_py.write_text(
        "import sys\nimport yt_dlp\n\nif __name__ == '__main__':\n    sys.exit(yt_dlp.main())\n",
        encoding="utf-8",
    )

    output_pyz.parent.mkdir(parents=True, exist_ok=True)
    tmp_out = output_pyz.with_suffix(".pyz.tmp")
    if tmp_out.exists():
        tmp_out.unlink()

    with zipfile.ZipFile(tmp_out, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for file_path in sorted(staging_dir.rglob("*")):
            if not file_path.is_file():
                continue
            if "__pycache__" in file_path.parts or file_path.suffix == ".pyc":
                continue
            arcname = file_path.relative_to(staging_dir).as_posix()
            zf.write(file_path, arcname)

    tmp_out.replace(output_pyz)


def _verify_zipapp(python_exe: Path, pyz_path: Path, expect_ejs: bool) -> None:
    ver = subprocess.run(
        [str(python_exe), "-I", "-X", "utf8", str(pyz_path), "--version"],
        capture_output=True,
        text=True,
        check=False,
    )
    if ver.returncode != 0:
        raise RuntimeError(
            f"zipapp --version failed (exit={ver.returncode}):\nstdout={ver.stdout}\nstderr={ver.stderr}"
        )

    probe = (
        "import sys; sys.path.insert(0, sys.argv[1]); "
        "import yt_dlp.extractor as e; "
        "names = {c.__name__ for c in e.gen_extractor_classes()}; "
        "assert 'YoutubeIE' in names and 'GenericIE' in names, f'missing extractors: {sorted(names)}'; "
    )
    if expect_ejs:
        probe += (
            "import yt_dlp_ejs.yt.solver as s; "
            "assert len(s.core()) > 1000 and len(s.lib()) > 1000, 'yt_dlp_ejs solver bundle missing'; "
        )
    probe += "print(f'extractors={len(names)}')"

    check = subprocess.run(
        [str(python_exe), "-I", "-X", "utf8", "-c", probe, str(pyz_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if check.returncode != 0:
        raise RuntimeError(
            f"zipapp extractor probe failed (exit={check.returncode}):\nstdout={check.stdout}\nstderr={check.stderr}"
        )
    print(f"[trim_yt_dlp] verified {pyz_path.name}: yt-dlp={ver.stdout.strip()} {check.stdout.strip()}")


def cmd_build_zipapp(args: argparse.Namespace) -> int:
    archive = Path(args.yt_dlp_archive).resolve()
    output = Path(args.output).resolve()
    ejs_wheel = Path(args.ejs_wheel).resolve() if args.ejs_wheel else None
    verify_py = Path(args.verify_python).resolve() if args.verify_python else Path(sys.executable)

    with tempfile.TemporaryDirectory(prefix="lumina-ytdlp-trim-") as tmp:
        staging = Path(tmp)
        yt_dlp_dir = _extract_yt_dlp_tree(archive, staging)
        kept, removed = _trim_extractors(yt_dlp_dir)
        if ejs_wheel is not None:
            _extract_ejs_wheel(ejs_wheel, staging)
        _write_zipapp(staging, output)
        size_kb = output.stat().st_size / 1024.0
        print(
            f"[trim_yt_dlp] built {output} ({size_kb:.1f} KiB, kept_extractor_files={kept}, removed={removed})"
        )

    _verify_zipapp(verify_py, output, expect_ejs=ejs_wheel is not None)
    return 0


def cmd_trim_python_embed(args: argparse.Namespace) -> int:
    py_dir = Path(args.python_dir).resolve()
    if not py_dir.is_dir():
        raise FileNotFoundError(f"python-embed directory not found: {py_dir}")

    for item in list(py_dir.iterdir()):
        low = item.name.lower()
        should_drop = (
            low in PYTHON_EMBED_REMOVE_TOP_NAMES
            or low.endswith(".pdb")
            or (low.startswith(PYTHON_EMBED_REMOVE_PREFIXES) and low.endswith(".dll"))
        )
        if should_drop:
            if item.is_dir():
                shutil.rmtree(item, ignore_errors=True)
            else:
                item.unlink(missing_ok=True)

    for zip_path in sorted(py_dir.glob("python3*.zip")):
        tmp_zip = zip_path.with_suffix(".zip.tmp")
        with (
            zipfile.ZipFile(zip_path, "r") as zin,
            zipfile.ZipFile(tmp_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zout,
        ):
            for info in zin.infolist():
                norm = info.filename.replace("\\", "/")
                if norm.startswith(STDLIB_ZIP_SKIP_PREFIXES):
                    continue
                zout.writestr(info, zin.read(info.filename))
        tmp_zip.replace(zip_path)

    py_exe = py_dir / ("python.exe" if os.name == "nt" else "python3")
    if py_exe.is_file():
        probe = subprocess.run(
            [
                str(py_exe),
                "-I",
                "-X",
                "utf8",
                "-c",
                "import ssl, urllib.request, json, sqlite3, zipimport, importlib.resources; print('python-embed OK')",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if probe.returncode != 0:
            raise RuntimeError(
                f"trimmed python-embed smoke test failed:\nstdout={probe.stdout}\nstderr={probe.stderr}"
            )
        print(f"[trim_yt_dlp] {probe.stdout.strip()} ({py_dir})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Lumina Audio yt-dlp & python-embed trimmer")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_zip = sub.add_parser("build-zipapp", help="Build YouTube-only yt-dlp .pyz zipapp")
    p_zip.add_argument("--yt-dlp-archive", required=True, help="Path to yt-dlp.tar.gz or wheel")
    p_zip.add_argument("--ejs-wheel", required=False, help="Optional yt_dlp_ejs wheel path")
    p_zip.add_argument("--output", required=True, help="Output .pyz path")
    p_zip.add_argument("--verify-python", required=False, help="Python executable for verification")
    p_zip.set_defaults(func=cmd_build_zipapp)

    p_py = sub.add_parser("trim-python-embed", help="Strip unused GUI/test modules from python-embed")
    p_py.add_argument("--python-dir", required=True, help="Extracted python-embed directory")
    p_py.set_defaults(func=cmd_trim_python_embed)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
