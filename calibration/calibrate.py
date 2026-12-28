#!/usr/bin/env python3
"""Measures how often flac-checker is right.

    make build
    calibration/calibrate.py FOLDER_WITH_GENUINE_FLACS

Takes 40 seconds of up to --limit files, turns each into fakes with ffmpeg,
checks everything and prints the verdicts per encoder. The originals are only
read; the fakes go to a temporary folder that is deleted at the end.
"""

import argparse
import collections
import json
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ENCODERS = {
    "MP3 128": ("mp3", ["-c:a", "libmp3lame", "-b:a", "128k"]),
    "MP3 192": ("mp3", ["-c:a", "libmp3lame", "-b:a", "192k"]),
    "MP3 V0": ("mp3", ["-c:a", "libmp3lame", "-q:a", "0"]),
    "MP3 320": ("mp3", ["-c:a", "libmp3lame", "-b:a", "320k"]),
    "AAC 128": ("m4a", ["-c:a", "aac", "-b:a", "128k"]),
    "AAC 256": ("m4a", ["-c:a", "aac", "-b:a", "256k"]),
    "Vorbis q6": ("ogg", ["-c:a", "libvorbis", "-q:a", "6"]),
    "Opus 128": ("opus", ["-c:a", "libopus", "-b:a", "128k"]),
}
CD = ["-ar", "44100", "-ac", "2", "-sample_fmt", "s16"]


def ffmpeg(*args):
    command = ["ffmpeg", "-nostdin", "-v", "error", "-threads", "1", *map(str, args)]
    subprocess.run(command, check=True)


def prepare(number, source, folder):
    """The excerpt and its fakes, all named after the number of the source."""
    wav = folder / f"{number}.wav"
    ffmpeg("-ss", 30, "-t", 40, "-i", source, "-map", "0:a:0", *CD, wav)
    if wav.stat().st_size < 3_000_000:
        print(f"Skipped, shorter than 45 seconds: {source}", file=sys.stderr)
        return
    ffmpeg("-i", wav, folder / "original" / f"{number}.flac")
    for name, (extension, options) in ENCODERS.items():
        lossy = folder / f"{number}-{name}.{extension}"
        ffmpeg("-i", wav, *options, lossy)
        ffmpeg("-i", lossy, *CD, folder / name / f"{number}.flac")
        lossy.unlink()
    wav.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("folder", type=Path)
    parser.add_argument("--limit", type=int, default=40)
    program = Path(__file__).parent.parent / "target/release/flac-checker"
    parser.add_argument("--program", type=Path, default=program)
    args = parser.parse_args()
    files = sorted(f for f in args.folder.rglob("*") if f.suffix.lower() == ".flac")
    # Spread over the whole folder rather than one album.
    files = files[:: max(1, len(files) // args.limit)][: args.limit]
    if not files:
        sys.exit("No FLAC files found.")

    with tempfile.TemporaryDirectory(prefix="flac-calibration-") as temp:
        temp = Path(temp)
        for name in ["original", *ENCODERS]:
            (temp / name).mkdir()
        with ThreadPoolExecutor(max(1, (os.cpu_count() or 4) - 2)) as pool:
            jobs = [pool.submit(prepare, i, f, temp) for i, f in enumerate(files)]
        for file, job in zip(files, jobs):
            if job.exception():
                print(f"Skipped {file}: {job.exception()}", file=sys.stderr)
        scan = subprocess.run(
            [args.program, "--scan", "--json", temp], stdout=subprocess.PIPE, text=True
        )
        results = [json.loads(line) for line in scan.stdout.splitlines()]

    verdicts = collections.defaultdict(collections.Counter)
    bad = []
    for result in results:
        path, report = Path(result["file"]), result["report"]
        kind = path.parent.name
        verdicts[kind][report["verdict"]] += 1
        if kind == "original" and report["verdict"] != "Clean":
            bad.append((files[int(path.stem)], report))
    columns = ["Lossy", "Suspicious", "Clean", "Unclear", "FakeHiRes", "Damaged"]
    print(f"{'':12}" + "".join(f"{c:>12}" for c in columns))
    for name in ["original", *ENCODERS]:
        print(f"{name:12}" + "".join(f"{verdicts[name][c]:12}" for c in columns))
    if bad:
        print("\nOriginals that were not found clean. Wrong, or not genuine after all:")
        for file, report in bad:
            print(f"  {file}\n    " + "\n    ".join(report["reasons"]))


if __name__ == "__main__":
    main()
