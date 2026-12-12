# Design Document

## Overview
**Purpose**: `convi` is a single-binary command-line converter that turns WebM recordings into MP3 (audio) or MP4 (video) files, with no external media tool required at runtime. It replaces scripting around ffmpeg / gst-transcoder-1.0 / gst-launch-1.0 with one shippable executable.
**Users**: developers and users who need quick, scriptable WebM → MP3/MP4 conversion on Linux, macOS, or Windows.
**Impact**: new greenfield Rust crate at the repository root plus a Dagger CI module; no existing code is modified.

### Goals
- WebM → MP3 and WebM → MP4 from one command, format inferred from the output extension.
- Single self-contained executable per platform (Linux x86_64, macOS ARM + Intel, Windows x86_64).
- Predictable CLI: clear stderr diagnostics, exit code 0 on success, non-zero on any failure, no partial output files left behind.
- Builds reproducible locally via the Dagger CI module.

### Non-Goals
- Input formats other than WebM; output formats other than MP3/MP4.
- Video transcoding (MP4 output remuxes VP8/VP9/AV1 video unchanged).
- Batch/watch mode, GUI, network input, editing, subtitles, hardware acceleration.

## Boundary Commitments

### This Spec Owns
- The `convi` CLI binary: argument parsing, output-format inference, exit codes, stderr diagnostics.
- WebM demuxing and audio decoding (Opus/Vorbis → PCM), MP3 encoding, and MP4 remuxing, all in-process.
- A minimal ISO-BMFF (MP4) muxer supporting `vp08`/`vp09`/`av01` video and `Opus`/LPCM audio tracks.
- The Dagger CI module (`ci/`) that builds and tests all target binaries.

### Out of Boundary
- Any input format besides WebM; any output besides MP3/MP4.
- Video codec transcoding (e.g., VP9 → H.264); if a WebM uses a video codec that cannot be represented in MP4 by this subset, the converter fails with a clear error (Requirement 5).
- Batch processing, watch mode, GUI, streaming input, subtitle tracks.
- Any use of ffmpeg, libav* (libavcodec/libavformat/libswscale/...), GStreamer, LAME, or any other C media component — as a runtime dependency, statically linked, vendored, or embedded in the binary. The media stack is pure Rust only; this is a hard constraint, not a preference.
- Hosted CI wiring (GitHub Actions etc.); the Dagger module is designed to be called from CI later but only local `dagger call` execution is in scope now.

### Allowed Dependencies
- Rust crates (crates.io): `clap` (CLI), `symphonia` with MKV/WebM format + Vorbis/PCM codec features and `symphonia-opus` (pure-Rust Opus decoder for Symphonia 0.6, registered via CodecRegistry), `rubato` (resampling), `rusty_mp3` (MP3 encode), `mp4-core` (MP4 box primitives), `thiserror`/`anyhow` (errors), `tempfile` (tests).
- Dagger engine + Go SDK for the `ci/` module; `ghcr.io/rust-cross/cargo-zigbuild` container image for cross builds.
- OS filesystem only at runtime. **Prohibited**: ffmpeg, libav*/libavcodec/libavformat, GStreamer, LAME, or any other C media framework or native media binary — not as a runtime dependency, not statically linked, not vendored, not embedded. Pure-Rust crates only; the CI dependency audit (`cargo tree`) enforces this.

### Revalidation Triggers
- Adding an input/output format or codec changes the converter contract and the CI matrix.
- Introducing any C media component (ffmpeg/libav*/GStreamer/LAME), even statically linked or embedded, is prohibited and would require a new spec decision overriding Requirement 6.4.
- Changing the CLI arguments or exit-code scheme breaks scripts using the tool.

## Architecture

### Architecture Pattern & Boundary Map
Pipeline pattern: `CLI → format dispatch → demux (WebM) → per-target pipeline → atomic file write`. All stages run in-process in one binary; the only external boundary is the filesystem.

```mermaid
flowchart LR
    A[convi CLI<br/>clap args] --> B{output ext}
    B -->|.mp3| C[WebM demux<br/>symphonia]
    B -->|.mp4| D[WebM demux<br/>symphonia]
    C --> E[audio decode<br/>Opus/Vorbis → PCM]
    E --> F[resample 44.1k stereo<br/>rubato]
    F --> G[MP3 encode<br/>rusty_mp3]
    D --> H[video packets passthrough<br/>vp08/vp09/av01]
    D --> I[audio: Opus passthrough<br/>or Vorbis → LPCM]
    H --> J[MP4 muxer<br/>mp4 module]
    I --> J
    G --> K[atomic write<br/>output.part → rename]
    J --> K
```

### Technology Stack

| Layer | Choice / Version | Role in Feature | Notes |
|-------|------------------|-----------------|-------|
| CLI | Rust 2024 edition, `clap` 4 (derive) | arg parsing, `--help`/`--version`, usage errors | exit code 2 on usage errors (clap default) |
| Language / runtime | Rust stable (pinned via `rust-toolchain.toml`) | entire binary | 100% safe Rust; no C deps in subset |
| Demux / decode | `symphonia` 0.6 (format-mkv covers WebM; codecs: vorbis, pcm) + `symphonia-opus` 0.1 (pure-Rust RFC 6716 Opus decoder registered via CodecRegistry) | WebM parsing, stream discovery, audio → PCM | pure Rust; symphonia itself ships no opus feature — symphonia-opus supplies it (recorded during implementation of task 1.2) |
| Resample | `rubato` | audio to 44.1 kHz stereo before MP3 encode | pure Rust |
| MP3 encode | `rusty_mp3` (Apache-2.0) | PCM → MP3, CBR 192 kbps default | pure Rust only; no C encoders (LAME/ffmpeg) permitted — see Boundary Commitments |
| MP4 mux | own `mp4` module over `mp4-core`/`iso_bmff` box primitives | progressive MP4 with faststart; vp08/vp09/av01 + Opus/LPCM sample entries | box primitives adopted, track muxing built |
| Errors | `thiserror` + `anyhow` | `ConviError` enum → stderr message + exit code | no diagnostics on stdout |
| CI | Dagger module (Go SDK) in `ci/`, `cargo-zigbuild` in `ghcr.io/rust-cross/cargo-zigbuild` image | `Build` (target matrix), `Test`, `Clippy`; run locally via `dagger call` | targets: x86_64-unknown-linux-musl, aarch64-apple-darwin, x86_64-apple-darwin, x86_64-pc-windows-gnu |

## File Structure Plan

Cargo crate at repository root (binary name `convi`); Dagger module in `ci/`.

```
Cargo.toml                  # crate manifest, binary = "convi", dependency pins
Cargo.lock
rust-toolchain.toml         # pinned stable toolchain for local + CI builds
src/
├── main.rs                 # entry point: parse CLI, dispatch conversion, map ConviError → exit code
├── cli.rs                  # clap Args: <input> <output>, format inference from output extension
├── error.rs                # ConviError (thiserror): io, invalid webm, no audio/video stream, unsupported codec, encode/mux
├── convert.rs              # orchestration: pick pipeline by extension, write via temp file + atomic rename
├── webm.rs                 # WebmInput: symphonia demuxer wrapper; open(), stream discovery, packet iterators
├── audio.rs                # decode selected audio track to PCM (symphonia), resample to 44.1 kHz stereo (rubato)
├── mp3.rs                  # PCM → MP3 via rusty_mp3 (CBR 192), write to writer
├── mp4/
│   ├── mod.rs              # Mp4Muxer: add video/audio track, append samples, finalize with faststart
│   └── boxes.rs            # ISO-BMFF box writing on mp4-core/iso_bmff primitives (vp08/vp09/av01/opus/sowt/dOps)
tests/
├── fixtures/               # small sample .webm files (official/CC0 sample media): vp9+opus, vp8+vorbis, opus-only, vp9-only
├── cli.rs                  # args, extension inference, usage errors, exit codes
├── mp3.rs                  # webm→mp3 happy path (verify with symphonia mp3 probe), no-audio error, partial-file cleanup
└── mp4.rs                  # webm→mp4 happy path (round-trip parse, assert streams), no-video error, unsupported-codec error
ci/
├── dagger.json             # Dagger module manifest (Go SDK, name "convi-ci")
├── go.mod / go.sum
└── main.go                 # Build(targets) matrix, Test, Clippy; artifacts exported as dist/<target>/convi[.exe]
```

No existing files are modified.

## System Flows

```mermaid
sequenceDiagram
    participant U as User
    participant C as convi CLI
    participant W as WebmInput (symphonia)
    participant P as pipeline (mp3 or mp4)
    participant F as filesystem
    U->>C: convi input.webm output.mp3
    C->>C: infer target from .mp3
    C->>W: open input.webm, list streams
    alt invalid/missing/non-WebM input
        W-->>C: error
        C-->>U: stderr diagnostic, exit 1
    end
    C->>P: convert (decode/encode or remux)
    P->>F: write output.part
    alt conversion fails
        P-->>C: error
        C->>F: delete output.part
        C-->>U: stderr diagnostic, exit 1
    end
    C->>F: rename output.part → output.mp3
    C-->>U: exit 0
```

## Requirements Traceability

| Requirement | Summary | Components | Interfaces | Flows |
|-------------|---------|------------|------------|-------|
| 1 | WebM input handling | `webm.rs` | `WebmInput::open`, `streams()` | sequence above (demux step) |
| 2 | WebM → MP3 | `audio.rs`, `mp3.rs` | `decode_audio_to_pcm`, `encode_mp3` | sequence above (.mp3 path) |
| 3 | WebM → MP4 | `mp4/mod.rs`, `mp4/boxes.rs` | `Mp4Muxer::{add_track, write_sample, finalize}` | sequence above (.mp4 path) |
| 4 | CLI | `cli.rs`, `main.rs` | `Args` (clap), extension inference | — |
| 5 | Errors / exit codes | `error.rs`, `convert.rs`, `main.rs` | `ConviError` → `ExitCode`, temp+rename write | error branches above |
| 6 | Self-contained cross-platform binaries | `Cargo.toml`, `rust-toolchain.toml`, `ci/` | Dagger `Build` matrix, musl static Linux target | — |

## Components and Interfaces

| Component | Layer | Intent | Req Coverage | Key Dependencies | Contracts |
|-----------|-------|--------|--------------|------------------|-----------|
| CLI (`cli.rs`, `main.rs`) | entry | parse args, dispatch, exit codes | 4, 5 | clap | `Args { input: PathBuf, output: PathBuf }` |
| WebmInput (`webm.rs`) | demux | open WebM, expose streams + packets | 1 | symphonia | `open(path) -> Result<WebmInput, ConviError>` |
| AudioDecoder (`audio.rs`) | decode | audio track → PCM 44.1 kHz stereo | 2 | symphonia codecs, rubato | `decode_audio_to_pcm(&WebmInput) -> Result<PcmBuffer, ConviError>` |
| Mp3Encoder (`mp3.rs`) | encode | PCM → MP3 bytes | 2 | rusty_mp3 | `encode_mp3(pcm) -> Result<Vec<u8>, ConviError>` |
| Mp4Muxer (`mp4/`) | mux | samples → progressive MP4 with faststart | 3 | mp4-core / iso_bmff | `Mp4Muxer` methods below |
| Converter dispatch (`convert.rs`) | orchestration | route by extension, atomic output write | 2, 3, 5 | all above | `convert(input, output) -> Result<(), ConviError>` |
| Dagger CI (`ci/main.go`) | build | matrix builds + tests, local `dagger call` | 6 | dagger Go SDK, cargo-zigbuild image | `Build(targets) -> Directory` |

### CLI
```rust
struct Args {
    /// Input WebM file
    input: PathBuf,
    /// Output file; format inferred from extension (.mp3 | .mp4)
    output: PathBuf,
}
// target format: enum Target { Mp3, Mp4 }  — from output extension; unknown ext → usage error, exit 2
```
- Preconditions: exactly two positional args; output extension `.mp3` or `.mp4`.
- Exit codes: `0` success; `1` runtime/conversion error (stderr diagnostic); `2` usage error (clap).
- Invariants: stdout stays clean; all diagnostics on stderr.

### WebmInput (Service interface)
```rust
struct StreamInfo { media_type: MediaType, codec: CodecId } // Audio | Video
impl WebmInput {
    fn open(path: &Path) -> Result<WebmInput, ConviError>;
    fn streams(&self) -> Vec<StreamInfo>;
    fn audio_track(&self) -> Option<Track>;
    fn video_track(&self) -> Option<Track>;
}
```
- Postconditions: `open` fails with `ConviError::InvalidWebm` for missing/unreadable/non-WebM input (Req 1.2, 1.3).

### Mp4Muxer (Service interface)
```rust
impl Mp4Muxer {
    fn new(w: impl Write) -> Self;
    fn add_video_track(&mut self, codec: VideoCodec) -> Result<TrackId, ConviError>; // Vp8 | Vp9 | Av1
    fn add_audio_track(&mut self, audio: AudioTrack) -> Result<TrackId, ConviError>; // Opus passthrough | Lpcm
    fn write_sample(&mut self, track: TrackId, data: &[u8], pts: Duration, keyframe: bool) -> Result<(), ConviError>;
    fn finalize(self) -> Result<(), ConviError>; // writes moov with faststart
}
```
- Invariants: at least one video track for MP4 output (Req 3.3); unsupported video codec → `ConviError::UnsupportedCodec` (Req 5.1).

## Error Handling

### Error Strategy
Single `ConviError` enum (thiserror) at `error.rs`; `main` maps it to exit code 1 and prints `error: <message>` to stderr. Usage errors (missing args, unknown extension) are handled by clap → exit code 2.

### Error Categories and Responses
| Category | Examples | Response | Req |
|----------|----------|----------|-----|
| Usage | missing args, unsupported output extension | clap usage message on stderr, exit 2, input not read | 4.3, 4.5 |
| Input | missing/unreadable file, non-WebM container | `ConviError::Io` / `InvalidWebm` → stderr, exit 1 | 1.2, 1.3 |
| Stream | no audio for MP3, no video for MP4 | `NoAudioStream` / `NoVideoStream` → stderr, exit 1, no output file created | 2.2, 3.3 |
| Codec | unsupported video codec for MP4, decode failure | `UnsupportedCodec` / `Decode` → stderr, exit 1 | 5.1 |
| Output | write failure, partial output | write to `output.part`, delete on failure, atomic rename on success | 5.1, 5.2 |

## Testing Strategy

### Unit Tests
- Extension → target inference: `.mp3`, `.mp4`, unknown, no extension (Req 4.2, 4.3).
- `ConviError` → exit-code mapping: every variant exits 1 with stderr message, stdout empty (Req 5).
- MP4 box serialization: `boxes.rs` writes well-formed `ftyp`/`moov`/`mdat` for each supported sample entry (vp08/vp09/av01/opus/sowt) (Req 3).
- MP3 frame header sanity on `encode_mp3` output (Req 2.1).

### Integration Tests
- Fixture `opus+vp9.webm` → `.mp3`: output parses as MP3 (probe with symphonia), contains audio (Req 2.1, 2.3).
- Fixture `opus+vp9.webm` → `.mp4`: output parses as MP4 (symphonia MP4 demuxer round-trip), has video + audio streams (Req 3.1, 3.2).
- Fixture `vorbis+vp8.webm` → `.mp4`: Vorbis audio becomes LPCM track (Req 3.2).
- Audio-only WebM → `.mp3` succeeds; → `.mp4` fails with no-video error, no output file (Req 3.3).
- Video-only WebM → `.mp4` succeeds; → `.mp3` fails with no-audio error (Req 2.2).
- Missing input file, non-WebM input, unknown output extension, missing args → correct stderr + exit codes (Req 1.2, 1.3, 4.3, 4.5).
- Failing conversion leaves no partial output file (simulate write error) (Req 5.2).

### E2E (CLI level)
- `convi --help` prints usage, exit 0 (Req 4.4).
- `convi in.webm out.mp3` end-to-end on each fixture, exit 0, output file exists and is non-empty (Req 5.3, 5.4).
- Real-file validation: run the release binary over local real-world WebM recordings (e.g. `~/Downloads/Career/*.webm`, seven VP9/Opus YouTube captures, 50–150 MB each — kept out of the repo) converting each to both `.mp3` and `.mp4` into a scratch dir; assert exit 0 and that each output probes as the correct format.

### CI (Dagger module, run locally)
- `dagger call -m ./ci test` runs `cargo test` in the Rust container.
- `dagger call -m ./ci clippy` runs clippy with `-D warnings`.
- `dagger call -m ./ci build export --path=dist/` produces `dist/<target>/convi[.exe]` for all four targets (Req 6.1, 6.2, 6.3).
- Dependency audit: assert `cargo tree` contains no ffmpeg/libav*/gstreamer/lame-related crates or native media libs — enforces the pure-Rust-only constraint (Req 6.4).

## Security Considerations
- Input files are untrusted: all parsing happens in memory-safe Rust (Symphonia, own muxer); no shell invocation, no temp extraction, so no command-injection or path-traversal surface beyond the user-supplied paths the user already controls.
- Output is written to a sibling `output.part` file and renamed; on any failure it is deleted, so a failed run never leaves a misleading partial media file.
