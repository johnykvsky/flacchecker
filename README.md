<img src="data/flac-checker.svg" alt="" width="96">

# FLAC Checker

Finds fake lossless FLAC files and measures their dynamics.

[![CI](https://github.com/johnykvsky/flacchecker/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/flacchecker/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Fjohnykvsky%2Fflacchecker%2Fmain%2FCargo.toml&query=%24.package.version&prefix=v&label=version&color=brightgreen)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-orange)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey)
![GUI: egui](https://img.shields.io/badge/GUI-egui-blue)

![The window: a list of checked files with their verdicts, and the spectrogram of a fake](screenshot.png)

## What it finds

| Verdict | Meaning |
|---|---|
| Fake: was lossy | The sound carries the frame grid of an MP3, AAC or Ogg Vorbis encoder. Strong evidence. |
| Fake hi-res | A CD-quality source, upsampled or padded to 24 bits. |
| Damaged | Broken or incomplete, or the sound does not match the file's checksum. |
| Suspicious | A hard cutoff below 20.6 kHz, or a weak trace of an encoder. Look at the spectrogram. |
| Cannot tell | Too short, too quiet or too heavily clipped. |
| Looks lossless | No traces found. |

It also shows the DR value, loudness, clipping, sudden holes in the sound (possible rip
errors) and mono stored as stereo. These do not change the verdict: a badly mastered CD
is still lossless.

## How it works

Lossy codecs cut the sound into frames and round weak frequencies to zero. Repeating the
same transform brings these zeros back, but only from the exact sample where the encoder
started. The app tries every start. Untouched sound looks the same from all of them;
decoded sound has one that stands out. This needs no cutoff, so it also works for most
MP3 files with 320 kbit/s.

## Usage

    flac-checker [FILE or FOLDER]...           open the window
    flac-checker --scan FILE or FOLDER...      print the results
    flac-checker --scan --json FILE or FOLDER...

In the window: drop files or folders, click a column title to sort, and use the arrow and
page keys to move through the list. F1 or the question mark explains the verdicts. Files
are only read, never changed.

![The help: what each verdict and column means](screenshot-help.png)

## Accuracy

Verdicts for 40-second excerpts of freely licensed music from archive.org that was not
used to choose the limits:

| Source | Fake: was lossy | Suspicious | Looks lossless |
|---|--:|--:|--:|
| original | 2 | 0 | 21 |
| MP3 128 | 23 | 0 | 0 |
| MP3 192 | 23 | 0 | 0 |
| MP3 V0 | 23 | 0 | 0 |
| MP3 320 | 20 | 2 | 1 |
| AAC 128 | 23 | 0 | 0 |
| AAC 256 | 22 | 0 | 1 |
| Vorbis q6 | 23 | 0 | 0 |
| Opus 128 | 1 | 18 | 4 |

Two of the originals are counted as fakes above. Both carry a grid that fits throughout
the file, so they were most likely lossy before they were uploaded. The fakes made from
these two are counted as well.

To repeat this with your own files, preferably your own CD rips (needs `ffmpeg`):

    make build
    calibration/calibrate.py FOLDER

The limits are at the top of `src/verdict.rs`.

## Limits

- "Looks lossless" means that nothing was found. It is not a proof.
- Opus, and sound that was resampled after decoding, has no grid the app knows. Only the
  cutoff gives it away, so it is at most "Suspicious".
- Some genuine recordings have a hard cutoff, for example from 32 kHz DAT.
- FLAC in an Ogg container is not supported.

## Install

Needs Rust 1.95 or newer.

    make build
    make install

Installs to `~/.local`. `make check` runs the linter and all tests.

## License

[MIT](LICENSE)
