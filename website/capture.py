#!/usr/bin/env python3
"""Rebuild the app screenshots from synthetic folders.

Build the app first with macos/Scripts/build-app.sh. Needs ImageMagick.
Creates /Users/Shared/Studio and /Users/Shared/Archive, then removes them.
"""
import os, random, shutil, subprocess, sys, tempfile
from datetime import datetime, timedelta
from pathlib import Path

root = Path(__file__).resolve().parent.parent
app = Path(os.environ.get("WHISK_APP", root / "dist/Whisk.app"))
output = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root / "docs/site"
studio, archive = Path("/Users/Shared/Studio"), Path("/Users/Shared/Archive")

# Sizes in bytes. A trailing slash is a folder. Large unselected files are sparse.
SOURCE = {
    "Artwork/": 0, "Artwork/Compass.svg": 33_000, "Artwork/Trail map.svg": 40_000, "Artwork/Ridge line.svg": 21_000,
    "Layouts/": 0, "Layouts/Guide.pdf": 2_200_000, "Layouts/Cover.pdf": 910_000, "Music/": 0, "References/": 0, "Research/": 0,
    "Field notes.md": 12_000, "Lake.png": 4_200_000, "Map index.csv": 87_000, "Shot list.txt": 5_100,
    "Waterfall.mov": 1_600_000_000, ".session": 900,
}
DESTINATION = {
    "Artwork/": 0, "Artwork/Compass.svg": 31_000, "Artwork/Old logo.svg": 18_000, "Artwork/Rough sketch.png": 640_000,
    "Artwork/Ridge line.svg": 21_000, "Drafts/": 0, "Layouts/": 0, "Layouts/Guide.pdf": 2_100_000,
    "Layouts/Cover.pdf": 910_000, "References/": 0, "Research/": 0,
    "Field notes.md": 10_000, "Map index.csv": 87_000, "Schedule.pdf": 850_000, "Winter.png": 6_500_000, ".session": 900,
}
MATCHING = {"Artwork/Ridge line.svg", "Layouts/Cover.pdf"}


def build(base, files, newest):
    base.mkdir()
    stamps = {}
    for index, (name, size) in enumerate(files.items()):
        path = base / name
        if name.endswith("/"):
            path.mkdir()
        elif size > 50_000_000:
            with path.open("wb") as file:
                file.truncate(size)
        else:
            path.write_bytes(random.Random(name + ("" if name in MATCHING else str(size))).randbytes(size))
        stamps[path] = datetime(2026, 12, 1, 9) if name in MATCHING else newest - timedelta(minutes=66 * index)
    for path in sorted(stamps, reverse=True):  # Children first, so folder dates stay put.
        os.utime(path, (stamps[path].timestamp(),) * 2)


def main():
    for path in (studio, archive):
        if path.exists() or path.is_symlink():
            sys.exit(f"{path} already exists. Move it first.")
    framework = next((root / "macos/.build/artifacts").glob("**/macos-*/Sparkle.framework")).parent
    with tempfile.TemporaryDirectory() as scratch:
        scratch = Path(scratch)
        entry = scratch / "WhiskApp.swift"
        source = (root / "macos/Sources/WhiskApp.swift").read_text()
        assert source.count("@main\n") == 1
        entry.write_text(source.replace("@main\n", ""))
        sources = [p for p in (root / "macos/Sources").rglob("*.swift") if p.name != entry.name]
        subprocess.run(["swiftc", "-swift-version", "6", "-O", "-wmo", "-parse-as-library", "-target", "arm64-apple-macos27.0",
                        "-I", root / "macos/CWhisk", "-Xcc", f"-I{root}/include", "-Xcc", f"-I{root}/target/release",
                        "-F", framework, "-Xlinker", "-rpath", "-Xlinker", framework, *sources, entry,
                        root / "website/capture.swift", root / "target/release/libwhisk.a", "-o", scratch / "capture"], check=True)
        shots = scratch / "shots"
        shots.mkdir()
        try:
            build(studio, SOURCE, datetime(2026, 12, 16, 13, 48))
            build(archive, DESTINATION, datetime(2026, 12, 13, 14, 21))
            subprocess.run([scratch / "capture", studio, archive, app, shots], check=True, timeout=120,
                           env={**os.environ, "HOME": str(scratch), "CFFIXED_USER_HOME": str(scratch)})
        finally:
            for path in (studio, archive):
                shutil.rmtree(path, ignore_errors=True)
        output.mkdir(parents=True, exist_ok=True)
        for shot in sorted(shots.glob("*.png")):
            subprocess.run(["magick", shot, "-strip", "-define", "webp:lossless=true", "-define", "webp:method=6",
                            output / f"{shot.stem}.webp"], check=True)
        print(f"Wrote {len(list(shots.glob('*.png')))} screenshots to {output}")


main()
