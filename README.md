# convi

**One command, one file: turn WebM recordings into MP3 or MP4.**

`convi` is a small counterpart to the ffmpeg command line for one everyday job:
you recorded a WebM file (a YouTube capture, a screen recorder, a browser
download) and you want a normal `.mp3` or `.mp4` out of it — without installing
ffmpeg, codec packs, or anything else. One self-contained executable, no
flags to learn.

## Install

**Linux (x86_64) or macOS (Apple Silicon / Intel)** — paste in a terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/norandom/convi/master/install.sh | sh
```

**Windows (x64)** — paste in PowerShell:

```powershell
irm https://raw.githubusercontent.com/norandom/convi/master/install.ps1 | iex
```

Both installers pick the right build for your machine from the
[releases page](https://github.com/norandom/convi/releases), check the
download against the published `SHA256SUMS`, put the binary on your `PATH`,
and run `convi --version` at the end so you can see it worked.

Prefer doing it by hand? Download `convi-<target>` from the
[releases page](https://github.com/norandom/convi/releases), make it
executable, and put it somewhere on your `PATH`. The Linux build is fully
static and runs on any x86_64 distro; nothing else is needed at runtime.

You are not supposed to build it yourself — every release is prebuilt.
(If you really want to: `cargo install --path .`, or run the same CI
pipeline locally with `dagger call -m ./ci ci`.)

## Use

```sh
convi input.webm output.mp3   # audio only: MP3, 192 kbps, 44.1 kHz stereo
convi input.webm output.mp4   # video + audio: fast-start MP4
```

- The output format comes from the output extension: `.mp3` or `.mp4`.
  Anything else is a usage error, and the input is never touched.
- Defaults are deliberately simple: MP3 is 192 kbps CBR at 44.1 kHz stereo;
  MP4 keeps the original video track (AV1, VP9 or VP8) and audio track
  (Opus), or stores Vorbis audio as uncompressed PCM.
- Output is written atomically: a partial file is never left behind, and a
  failed conversion cannot damage the file you already had.
- Exit codes: `0` success, `1` conversion failure (message on stderr),
  `2` usage error. stdout stays clean, so it is safe to script around.
- On a terminal you get a live progress display while it works — a byte
  bar and stage updates, ending in a `✓ input → output (size)` line. It
  all goes to stderr; when your output is piped or redirected, convi is
  completely silent.

## What convi is — and is not

convi does **not** contain any codec code of its own. It is a thin, careful
pipeline of pure-Rust media libraries — the ffmpeg-style part is the
command-line shape (`input → output`), not the codec engine inside. Every
format job is delegated:

| Job | Library |
|---|---|
| Reading WebM/Matroska containers | [symphonia](https://github.com/pdeljanov/Symphonia) |
| Decoding Opus audio | [symphonia-opus](https://github.com/jiztastamablastamarang/symphonia-opus) (pure Rust, no libopus) |
| Decoding Vorbis audio | symphonia |
| Resampling to 44.1 kHz stereo | [rubato](https://github.com/HEnquist/rubato) |
| Encoding MP3 | [rusty_mp3](https://github.com/Remade-With-Rust/remade_ffmpeg_rs) — the first pure-Rust MP3 encoder, LAME-style gapless tags |
| Writing the MP4 container | [mp4-core](https://github.com/WyattAu/mp4-core) |
| CLI parsing and errors | [clap](https://github.com/clap-rs/clap), [thiserror](https://github.com/dtolnay/thiserror) |

No ffmpeg, no libav, no GStreamer, no LAME binary, no system codec packs —
not linked, not vendored, not embedded. CI fails the build if any of those
appear in the dependency tree, so the binary you install is the same
self-contained file everywhere: Linux, macOS and Windows.

## The bigger idea

convi is meant to grow into a simple cross-platform file converter:
drop a file onto a window, get the converted file back — plus a CLI and a
TUI for people who live in a terminal. One set of simple defaults behind
all of them, no codec menus, no profiles. The working core today is the
CLI you read about above; the drag-and-drop interface and TUI are the next
steps on that road.

## License

[MIT](LICENSE) — use it, ship it, fold it into whatever you like.

