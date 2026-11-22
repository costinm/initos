#!/usr/bin/env python3
"""Compress kernel firmware before composefs hashes it; never follow directory links."""
import os
from pathlib import Path
import subprocess
import sys


def preserve(path):
    """Keep known direct-open consumers and ancillary/native-compressed data."""
    name = path.name.lower()
    return (
        path.parts[0] in {"nvidia", "edid", "amd-ucode", "intel-ucode"}
        or any(part.startswith("sof") for part in path.parts)
        or name.startswith(("license", "licence", "readme", "notice", "whence"))
        or name in {"regulatory.db", "regulatory.db.p7s"}
        or name.endswith((".xz", ".zst", ".gz", ".bz2", ".zip", ".txt",
                          ".md", ".rst", ".json", ".xml", ".yaml", ".yml",
                          ".conf", ".cfg", ".tplg", ".p7s", ".pem"))
    )


def compress(root):
    root = root.resolve()
    files, links = [], []
    for directory, dirs, names in os.walk(root, followlinks=False):
        for name in dirs + names:
            path = Path(directory) / name
            if path.is_symlink():
                links.append(path)
            elif path.is_file():
                files.append(path)
    selected = {p for p in files if not preserve(p.relative_to(root))}
    # Resolve the whole alias chain BEFORE renaming anything. A direct-open
    # alias requires its backing bytes to remain uncompressed too.
    targets = {}
    for link in links:
        target = link.resolve(strict=True)
        if not target.is_relative_to(root):
            raise ValueError(f"firmware symlink escapes tree: {link}")
        if target.is_dir() and preserve(link.relative_to(root)):
            # A direct-open directory alias protects everything below it.
            selected = {p for p in selected if not p.is_relative_to(target)}
        if target.is_file():
            targets[link] = target
            if preserve(link.relative_to(root)):
                selected.discard(target)
    renamed = selected | {p for p, target in targets.items() if target in selected}
    for path in renamed:
        if os.path.lexists(str(path) + ".zst"):
            raise ValueError(f"compression destination already exists: {path}.zst")
    # Single-thread frames, no timestamp or long-distance window. All decisions
    # depend on logical names, not host CPU count or file traversal order.
    for path in sorted(selected):
        output = Path(str(path) + ".zst")
        subprocess.run(["zstd", "-q", "--no-progress", "-T1", "-19",
                        "--check", str(path), "-o", str(output)], check=True)
        output.chmod(path.stat().st_mode & 0o777)
        path.unlink()
    for link in sorted(renamed - selected):
        # Point straight to the final regular file, including through an alias
        # chain or directory alias; no raw-name link may expose compressed bytes.
        target = Path(str(targets[link]) + ".zst")
        Path(str(link) + ".zst").symlink_to(os.path.relpath(target, link.parent))
        link.unlink()
    print(f"Compressed {len(selected)} firmware files; rewrote {len(renamed - selected)} aliases")


if __name__ == "__main__":
    compress(Path(sys.argv[1]))
