# Implementation Plan

- [ ] 1. Foundation: crate scaffolding, pure-Rust dependencies, CLI/error skeleton, test fixtures
- [x] 1.1 Create the Cargo crate at the repo root: `Cargo.toml` (binary name `convi`), `Cargo.lock`, pinned `rust-toolchain.toml`, `.gitignore` for `target/` and `dist/`, plus a stub `src/main.rs` so the crate has a buildable target
  - Observable completion: `cargo build --release` succeeds and produces `target/release/convi`
  - _Requirements: 6.1_
- [x] 1.2 Add pure-Rust dependencies only: `clap` (derive), `symphonia` (mkv/webm format + opus/vorbis/pcm codec features), `rubato`, `rusty_mp3`, `mp4-core` or `iso_bmff`, `thiserror`; add a `cargo tree`-based audit (script + unit test) that fails if any ffmpeg/libav*/gstreamer/lame-related crate or native media lib appears
  - Observable completion: `cargo tree` output is clean and the audit test passes
  - _Requirements: 6.4_
- [x] 1.3 CLI skeleton: `clap` derive `Args` with positional input/output in `src/cli.rs` plus a minimal `src/main.rs` that parses args (1.3 owns arg parsing in main.rs; 1.4 adds exit-code mapping; 5.2 does final wiring)
  - Observable completion: `convi --help` prints usage and exits 0; running with no arguments prints a usage error and exits 2
  - _Boundary: CLI (cli.rs, main.rs arg parsing)_
  - _Requirements: 4.1, 4.4, 4.5_
- [x] 1.4 Create `src/error.rs` with the full `ConviError` enum covering every variant used anywhere in the crate (`Io`, `InvalidWebm`, `NoAudioStream`, `NoVideoStream`, `UnsupportedCodec`, `Decode`, `Encode`, `Mux`, `OutputWrite`) and add the exit-code mapping to `main()` (1.4 owns error mapping in main.rs): 0 on success, 1 on conversion errors with diagnostics on stderr only, 2 on clap usage errors; stdout stays clean. Later tasks must reuse these variants rather than adding new ones
  - Observable completion: a unit test maps every error variant to exit 1 + stderr message, and stdout remains empty
  - _Boundary: error framework (error.rs, main.rs exit-code mapping)_
  - _Requirements: 5.1, 5.3, 5.4_
- [x] 1.5 Commit small sample WebM files under `tests/fixtures/` (vp9+opus, vp8+vorbis, opus-only, vp9-only; official/CC0 sample media)
  - Observable completion: a throwaway probe using symphonia directly (independent of `src/webm.rs`, which does not exist yet) confirms each fixture opens as WebM with the expected streams
  - _Requirements: 1.1, 2.1, 3.1_

- [ ] 2. WebM demux layer (`src/webm.rs`)
- [x] 2.1 Implement `WebmInput`: open a file, discover audio/video streams and their codecs via symphonia; missing/unreadable/non-WebM input maps to the existing `Io`/`InvalidWebm` variants. Not parallel: uses fixtures from 1.5 (covered by ordering)
  - Observable completion: opening each fixture lists the correct audio/video streams; opening a non-WebM file fails with `InvalidWebm`
  - _Boundary: WebmInput_
  - _Requirements: 1.1, 1.2, 1.3_

- [ ] 3. WebM to MP3 pipeline (`src/audio.rs`, `src/mp3.rs`)
- [x] 3.1 Decode the selected audio track (Opus/Vorbis) to PCM via symphonia decoders; input with no audio stream fails with `NoAudioStream` and creates no output file. Not parallel: needs `WebmInput` from 2.1 (covered by ordering)
  - Observable completion: decoding the opus and vorbis fixtures yields non-empty PCM at the source sample rate
  - _Boundary: AudioDecoder (audio.rs)_
  - _Requirements: 2.2, 5.1_
- [x] 3.2 Resample PCM to 44.1 kHz stereo with `rubato` and encode MP3 (CBR 192 kbps) with `rusty_mp3`, writing to the writer supplied by the dispatcher. Not parallel: needs PCM from 3.1
  - Observable completion: encoded output probes as valid MP3 via symphonia in tests
  - _Boundary: Mp3Encoder (mp3.rs)_
  - _Requirements: 2.1_

- [ ] 4. WebM to MP4 pipeline (`src/mp4/mod.rs`, `src/mp4/boxes.rs`)
- [x] 4.1 (P) Implement ISO-BMFF box writing (`boxes.rs`) on `mp4-core`/`iso_bmff` primitives: `ftyp`/`moov`/`mdat`, sample entries for vp08/vp09/av01 video, Opus (with `dOps`) and sowt LPCM audio. Parallel-safe: touches only `src/mp4/boxes.rs`, needs only the 1.2 dependencies
  - Observable completion: a unit test serializes a minimal MP4 that symphonia's MP4 demuxer parses back with the expected track
  - _Boundary: Mp4Muxer (boxes.rs)_
  - _Requirements: 3.1_
- [x] 4.2 Build the remux logic (`mod.rs`): video packets pass through unchanged, Opus audio passes through, Vorbis audio decodes to LPCM; no video stream fails with `NoVideoStream`, unsupported video codec fails with `UnsupportedCodec`; finalize writes moov with faststart. Not parallel: needs box writers from 4.1 and stream discovery from 2.1 (covered by ordering)
  - Observable completion: converting the vp9+opus fixture yields an MP4 that round-trips through symphonia with video+audio streams intact
  - _Boundary: Mp4Muxer (mod.rs)_
  - _Requirements: 3.1, 3.2, 3.3, 5.1_

- [ ] 5. Integration: dispatch and end-to-end wiring (`src/convert.rs`, `src/main.rs`)
- [x] 5.1 Implement `src/convert.rs`: route by output extension to the MP3 or MP4 pipeline; unknown extension returns a usage error (exit 2 semantics) before the input is read; shared atomic output write: write `<output>.part`, rename on success, delete the partial file on failure
  - Observable completion: calling `convert()` directly with an unknown extension fails before any input read, and a forced mid-conversion failure leaves neither the output file nor a `.part` file behind (also exercised end-to-end in 6.2)
  - _Boundary: Converter dispatch (convert.rs)_
  - _Requirements: 2.3, 4.2, 4.3, 5.2_
- [x] 5.2 Explicit integration task: wire `main()` to parse args, run `convert()`, map the result to the exit code
  - Observable completion: `convi tests/fixtures/opus+vp9.webm /tmp/out.mp3` exits 0 and `/tmp/out.mp3` is a non-empty valid MP3; `convi fixture.webm out.xyz` exits 2 without reading the input
  - _Boundary: CLI (main.rs, cli.rs) wired to Converter dispatch_
  - _Depends: 3.2, 4.2_
  - _Requirements: 4.1, 4.3, 5.3, 5.4_

- [ ] 6. Validation: automated tests
- [x] 6.1 Unit tests (`tests/cli.rs`): output-extension inference, error-to-exit-code mapping (stderr only, stdout clean), MP4 box serialization, MP3 frame header sanity
  - Observable completion: `cargo test` unit suite is green
  - _Boundary: tests/cli.rs_
  - _Requirements: 3.1, 4.2, 4.3, 5.1, 5.3, 5.4_
- [x] 6.2 (P) Integration tests (`tests/mp3.rs`, `tests/mp4.rs`): MP3 happy path probed with symphonia; MP4 round-trip via symphonia MP4 demuxer (video+audio preserved, vorbis becomes LPCM); audio-only WebM succeeds to MP3 and fails to MP4; video-only WebM succeeds to MP4 and fails to MP3; missing file, non-WebM input, unknown extension via the built binary; partial-output cleanup on failure
  - Observable completion: `cargo test --test mp3 --test mp4` is green, including all error cases
  - _Boundary: tests/mp3.rs, tests/mp4.rs_
  - _Depends: 5.2_
  - _Requirements: 1.1, 1.2, 1.3, 2.1, 2.2, 2.3, 3.1, 3.2, 3.3, 5.1, 5.2_
- [x] 6.3 Real-world validation: run the release binary over every `~/Downloads/Career/*.webm` (7 real YouTube captures, 50-150 MB each; files stay local and are not committed), converting each to both `.mp3` and `.mp4` into a scratch dir; assert exit 0 and correct format probe for each output; record the results as a validation note in the spec directory
  - Observable completion: all 14 conversions (7 files x 2 formats) exit 0 and probe correctly
  - _Requirements: 2.1, 3.1, 5.3, 6.1_

- [ ] 7. Dagger CI module (`ci/`)
- [ ] 7.1 Scaffold the Dagger module (Go SDK): `ci/dagger.json`, `ci/go.mod`, `ci/main.go` with `Test` and `Clippy` functions running cargo in a pinned Rust container mounted over the repo
  - Observable completion: `dagger call -m ./ci test` and `dagger call -m ./ci clippy` pass locally
  - _Boundary: ci/ Dagger module_
  - _Requirements: 6.3_
- [ ] 7.2 Add the `Build` matrix function using cargo-zigbuild in the `ghcr.io/rust-cross/cargo-zigbuild` image for x86_64-unknown-linux-musl, aarch64-apple-darwin, x86_64-apple-darwin, x86_64-pc-windows-gnu
  - Observable completion: `dagger call -m ./ci build export --path=dist/` produces `dist/<target>/convi[.exe]` for all four targets; the linux-musl binary is fully static (`ldd` reports "not a dynamic executable")
  - _Boundary: ci/ Dagger module_
  - _Depends: 7.1_
  - _Requirements: 6.1, 6.2, 6.3_
- [ ] 7.3 Add the CI dependency-audit step: fail the pipeline if `cargo tree` lists any ffmpeg/libav*/gstreamer/lame-related crate or native media library
  - Observable completion: `dagger call -m ./ci audit` passes on the current tree and fails when a forbidden crate is artificially added
  - _Boundary: ci/ Dagger module_
  - _Depends: 7.1_
  - _Requirements: 6.4_

## Implementation Notes
- Symphonia 0.6.1 has no `opus` feature; Opus decode comes from `symphonia-opus` 0.1.3 (pure Rust, MPL-2.0, forbid(unsafe)). Task 3.1 must build a custom `CodecRegistry` (Symphonia defaults + Opus registered at `Tier::Fallback`).
- rusty_mp3 API (v1.2.5): `Mp3Encoder::new(Mp3EncoderConfig { bitrate_kbps: 192, .. })`, `push_pcm_f32(interleaved, channels, sample_rate)` (first push fixes 44.1 kHz stereo MPEG-1 Layer III), drain via `next_packet` handling `Error::Again`/`Error::Eof`, `finish()` writes the LAME-tag gapless frame. Also exposes `Mp3Decoder` for round-trip testing.
- mp4-core 0.3.2 chosen over iso_bmff (generic `leaf`/`container`/`full_box_container_box` primitives; iso_bmff's Muxer Codec enum lacks VP8 and LPCM/sowt). Added with `features = ["std"]`.
- Task 6.2 must add symphonia `mp3` + `isomp4` features (or a dev-dependency) in its own boundary for output probing — expected, not drift.
- scripts/audit_deps.sh `-sys` rule is deliberately over-strict; it would false-positive on a Windows host tree (clap's target-gated windows-sys, an OS console binding, not a media component). CI audit (task 7.3) runs in the Linux container, so this is latent only.
- Fixture names (task 1.5): tests/fixtures/{opus+vp9.webm, vorbis+vp8.webm, opus-only.webm, vp9-only.webm} + SOURCES.md (keep SOURCES.md with the binaries: two fixtures are CC BY and need the attribution strings). Symphonia probe suite: tests/fixtures_probe.rs.
- Task 4.2 (from 4.1 review): opus_in_isobmff whole-file conformance beyond the box set — Edit List (elst for Opus pre-skip/end-padding trimming) and roll group (sgpd pre-roll) are NOT yet emitted; 4.2's moov assembly must decide (elst strongly recommended for Opus tracks), 6.2's symphonia round-trip is the gate. ftyp currently omits the 'Opus' brand (iso2 satisfies the minimal requirement); boxes.rs has OpusHead::from_opus_head_packet for CodecPrivate glue. VP9 color defaults BT.709/limited/8-bit are overridable per-track in 4.2.
- Task 4.2 (from review): Mp4Muxer remux is reviewer-verified byte-identical for all fixtures (faststart ftyp->moov->mdat, elst pre-skip 312, stss bit-parsed from VP8/VP9/AV1 frame markers since symphonia 0.6 has no keyframe flag, Vorbis two-pass via WebmInput::reopen). AV1 sequence-header parser had two spec bugs caught in review (reduced_still_picture phantom frame-id bits; phantom buffer_model f(5)) — lesson: hand-built test headers must use NONZERO values past every branch so bit-desyncs cannot pass by collision with zeros, and test writers must not mirror reader bugs. No AV1 fixture exists; parser is pinned by spec-shaped nonzero-value tests only. Non-tested (suggestion level): negative-video-pts->Mux guard, vorbis test compares only sample 0 (reviewer verified all 226 independently).
- MP4 timescales (4.2 decisions): video 90 kHz, Opus 48 kHz (opus_in_isobmff mandate), sowt = sample rate; movie timescale follows the edit-bearing audio track.
- Task 6.3 finding (fixed in 6.3): real YouTube AV1 captures carry the full MP4-style 4-byte `AV1CodecConfigurationRecord` (marker|version 0x81, profile/level, tier/bitdepth/monochrome/subsampling, presentation-delay byte) in the WebM CodecPrivate, not bare config OBUs — the record's marker bit is the OBU forbidden_bit and failed the OBU walk. `av1_private_obus` (src/mp4/mod.rs) detects and strips the record, carries its `initial_presentation_delay` into `av1C` when present, and passes the stripped OBUs as `configOBUs`; bare-OBUs private is unchanged. Regression test uses the real capture's 21-byte CodecPrivate. Results: validation.md (all 14 conversions exit 0, probe correct, durations within ~10 ms).
