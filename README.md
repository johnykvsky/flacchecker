# spekinfo

Finds fake lossless music files, shows their spectrogram and measures their dynamics.
Reads FLAC, WavPack, APE, ALAC, WAV, AIFF, MP3, AAC and Ogg Vorbis.

[![CI](https://github.com/johnykvsky/spekinfo/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/johnykvsky/spekinfo/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Fjohnykvsky%2Fspekinfo%2Fmain%2FCargo.toml&query=%24.package.version&prefix=v&label=version&color=brightgreen)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![Rust 1.97.1+](https://img.shields.io/badge/rust-1.97.1%2B-orange)
![Platform: Linux](https://img.shields.io/badge/platform-Linux-lightgrey)
![GUI: egui](https://img.shields.io/badge/GUI-egui-blue)

![One file: the verdict, the numbers behind it, and the spectrogram of a fake](screenshot.png)

**spekinfo or [Spek](https://github.com/alexkay/spek)?** Spek draws a spectrogram and leaves
the judging to you. spekinfo draws one too, but also tells whether the file is a fake, checks
it for damage, measures DR and loudness, compares two files side by side, and does whole
folders at once. Spek reads more formats and has more settings for the picture.
[More, with a benchmark](#compared-with-spek)

## What it finds

| Verdict | Meaning |
|---|---|
| Fake: was lossy | The sound carries the frame grid of an MP3, AAC or Ogg Vorbis encoder. Strong evidence. |
| Fake hi-res | A CD-quality source, upsampled or padded to 24 bits. |
| Damaged | Broken or incomplete, or the sound does not match the file's checksum. |
| Suspicious | A hard cutoff below 20.6 kHz, or a weak trace of an encoder. Look at the spectrogram. |
| Cannot tell | Too short, too quiet or too heavily clipped. |
| Looks lossless | No traces found. |
| Lossy format | An MP3, AAC or Ogg Vorbis file. It does not claim to be lossless, so there is nothing to find out. |

It also shows the DR value, loudness, clipping, sudden holes in the sound (possible rip
errors) and mono stored as stereo. These do not change the verdict: a badly mastered CD
is still lossless.

## Formats

| Format | Files | What you get |
|---|---|---|
| FLAC | `.flac`, `.oga`, `.ogg` | Everything, also the checksum of the sound |
| WavPack, APE | `.wv`, `.ape` | Everything: each part of the sound has its own checksum |
| ALAC, WAV, AIFF | `.m4a`, `.wav`, `.aif`, `.aiff`, `.aifc` | Everything but a checksum: they have none, so some damage does not show |
| MP3, MP2, AAC, Ogg Vorbis | `.mp3`, `.mp2`, `.m4a`, `.aac`, `.ogg` | Spectrogram, cutoff, dynamics and loudness, but no verdict |

## How it works

Lossy codecs cut the sound into frames and round weak frequencies to zero. Repeating the
same transform brings these zeros back, but only from the exact sample where the encoder
started. The app tries every start. Untouched sound looks the same from all of them;
decoded sound has one that stands out. This needs no cutoff, so it also works for most
MP3 files with 320 kbit/s.

## Usage

    spekinfo [FILE or FOLDER]...           open the window
    spekinfo --scan FILE or FOLDER...      print the results
    spekinfo --scan --json FILE or FOLDER...

Drop a file on the window, or open it with the first button. Point at the spectrogram to
see time, frequency and loudness there. The line near its top is the highest frequency that
such a file can hold: good files often reach it, most lossy ones stop below. F1 or the
question mark explains the verdicts. Files are only read, never changed.

For stereo files you can choose to see both channels, or only the left or right one. The
verdict always covers both.

The disk button, or Ctrl+S, saves the results as a PNG picture, also of a comparison.

To compare two files, drop both, or select them with the second button. Both share the same
scales, and clear differences are highlighted. Escape goes back.

With no comparison or dialog open, Escape quits.

![Two files side by side: the original, and an MP3 made from it](screenshot-compare.png)

The third button checks a whole folder, as does dropping one: a table shows the verdict and
the numbers for every file. Double-click a file to see its spectrogram. With Ctrl+click you
can select a second one, and compare the two.

Folders inside it are left out until you turn on "Include subfolders", so that opening a
large drive does not check all of it. Files that are checked already are not checked again.
The check goes on in the background, and "Stop" ends it. On the command line, `--scan`
always includes subfolders.

With a file from the folder open, the previous and the next one are at the bottom of the
window: click them, or use the arrow keys.

![A folder: every file with its verdict, cutoff, dynamics and loudness](screenshot-folder.png)

![The help: what each verdict and column means](screenshot-help.png)

The music in the pictures is "The Decision" by Loyalty Freak Music (public domain, CC0). The
fake and the MP3 were made from it. So were the files in the folder, and their names are
made up.

## Use with bluflac

[bluflac](https://github.com/johnykvsky/bluflac) saves the lossless audio of Blu-ray, DVD and
DVD-Audio discs as FLAC. It can start spekinfo after each rip to FLAC, and add the DR, loudness,
peak and verdict of every track to the album's `info.txt`.

This is off at first. To turn it on, set `spekrust_enabled = true` in
`~/.config/bluflac/config.toml`, or use `bluflac rip --check` for a single rip.
bluflac still looks for a program with the old name, spekrust, so also write down where this
one is: `spekrust_path = "~/.local/bin/spekinfo"`.
[More in its readme](https://github.com/johnykvsky/bluflac#check-with-spekrust)

## Compared with Spek

[Spek](https://github.com/alexkay/spek) is a well-known free program that draws the
spectrogram of an audio file. It is written in C++, uses FFmpeg and wxWidgets, and also
runs on Windows, macOS and BSD. Its latest release, 0.8.5, is from January 2023, and the
latest change to its code from July 2023 (as of December 2026).

spekinfo is inspired by Spek, and its name is a nod to it. It is a separate program, with
no shared code and no connection to that project.

| | spekinfo | Spek |
|---|---|---|
| Purpose | Tells whether a file is really lossless | Shows a spectrogram, you judge it |
| Formats | [The common ones](#formats), lossless and lossy | Nearly every audio format |
| Files at once | One, two side by side, or whole folders | One |
| Verdict, checksum, DR, loudness | Yes | No |
| Command line results, JSON | Yes | No |
| Spectrogram | Choice of channel, other settings are fixed | Choice of window size, range, colours and channel |
| Saves the picture | Yes, as PNG, with the verdict and the numbers | Yes, as PNG |

Time to read one file and calculate a spectrogram with 900 columns, without a window:

| File | spekinfo | Spek | spekinfo, CPU time | Spek, CPU time |
|---|--:|--:|--:|--:|
| 8 s, 16bit/44.1kHz | 23 ms | 21 ms | 20 ms | 65 ms |
| 4 min, 16bit/44.1kHz | 197 ms | 157 ms | 190 ms | 277 ms |
| 4 min, 24bit/96kHz | 451 ms | 333 ms | 440 ms | 569 ms |
| 4 min, 24bit/192kHz | 738 ms | 620 ms | 730 ms | 1067 ms |
| 4 min, 32bit/44.1kHz | 323 ms | 213 ms | 310 ms | 344 ms |
| 1 hour, 16bit/44.1kHz | 2.9 s | 2.3 s | 2.9 s | 3.8 s |

Spek is faster because it uses two threads. spekinfo uses one, and less CPU time in
total. It needed 6 MB of memory, Spek about 53 MB.

The full check, which Spek does not have, takes 1.1 seconds for a 4 minute CD track, and
2.6 seconds for 12 of them, as it uses several cores.

Measured with FLAC files in December 2026 on a Ryzen 7 5800H: the median of 5 to 15 runs, with generated
noise and the files already in memory. Spek was version 0.8.5 from its repository, with
its default settings and one change: a function that is gone from FFmpeg 9 was replaced by
its successor. Spek analyses one channel, spekinfo both.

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
- FLAC inside Ogg is read up to 24 bits, all other FLAC up to 32.
- Opus and WMA files are not supported. Of AAC, only the plain kind in mono or stereo is:
  HE-AAC (AAC+), as used by many radio streams, is refused.
- WavPack is read in mono or stereo, with 16 to 32 bits. Its lossy (hybrid) kind and DSD are
  refused. APE files need to be made by Monkey's Audio 3.95 or newer, without floating point.
- In FLAC, WavPack and APE files the check goes on after a broken place. In other formats,
  small damage may not be noticed.

## Download

[Releases](https://github.com/johnykvsky/spekinfo/releases) have a build for x86-64, made on
Ubuntu 24.04: it needs glibc 2.39 or newer, and OpenGL. To install it for the current user,
with `~/.local/bin` in your `PATH`:

    tar -xzf spekinfo-*-linux-x86_64.tar.gz -C ~/.local --strip-components=1
    update-desktop-database ~/.local/share/applications

## Build and install

Needs Rust 1.97.1 or newer, and OpenGL to run.

    make build
    make install

Installs to `~/.local`. `make check` runs the linter and all tests.

## License

[MIT](LICENSE). The WavPack decoder, [wavicle](https://crates.io/crates/wavicle), is under the
MPL-2.0.
