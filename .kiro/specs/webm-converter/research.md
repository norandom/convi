# Research & Design Decisions

## Summary
- **Feature**: `webm-converter`
- **Discovery Scope**: New Feature (greenfield) — full discovery executed via WebSearch on the Rust media stack and Dagger CI cross-compilation.
- **Key Findings**:
  - Symphonia is a pure-Rust, actively maintained demux/decode library covering WebM/MKV containers and Opus/Vorbis/MP3/AAC/PCM audio codecs — it covers all demux + audio-decode needs with 100% safe Rust.
  - Pure-Rust MP3 encoders exist (e.g. `rusty_mp3`, Apache-2.0, no C/FFI), so the MP3 path needs no C toolchain; statically-vendored LAME (`mp3lame-encoder`) is the quality-max alternative.
  - MP4 output can be a **remux** (no video transcode): a thin ISO-BMFF muxer over box primitives (`iso_bmff` / `mp4-core`) supporting `vp08`/`vp09`/`av01` video passthrough and Opus passthrough or LPCM audio. `muxide` was rejected because it lacks VP8/VP9 sample entries, which are the common WebM video codecs.
  - Cross-compiling Linux/macOS/Windows binaries from one Linux CI container is well-trodden with `cargo-zigbuild` inside a `ghcr.io/rust-cross/cargo-zigbuild` image, orchestrated by a Dagger module (Go SDK) that runs identically locally (`dagger call`) and in CI.

## Research Log

### WebM demux + audio decode in Rust
- **Context**: Requirements 1–2 need WebM container parsing and Opus/Vorbis decode without external tools.
- **Sources Consulted**: github.com/pdeljanov/Symphonia, lib.rs/crates/symphonia, pdeljanov-symphonia.mintlify.app
- **Findings**: Symphonia supports MKV/WebM demuxing (`symphonia-format-mkv`) and Opus, Vorbis, MP3, AAC, FLAC, PCM decoders. Pure Rust, safe, modular via feature flags (`opt-simd`, per-format features).
- **Implications**: Use Symphonia for `webm.rs` (stream discovery) and `audio.rs` (decode to PCM). No video decoding is needed anywhere in the subset.

### MP3 encoding in Rust
- **Context**: Requirement 2 needs PCM → MP3 encoding inside a single self-contained binary.
- **Sources Consulted**: lib.rs crates `rusty_mp3`, `sori-mp3`, `shine-rs`, `oxideav-mp3`, `lame`, `mp3lame-sys`, `mp3lame-encoder`.
- **Findings**: `rusty_mp3` is a pure-Rust CBR/VBR encoder, Apache-2.0, zero C dependencies. `mp3lame-encoder`/`lame` statically compile LAME 3.100 (LGPL) — best quality but adds a C build and LGPL obligations.
- **Implications**: Adopt `rusty_mp3` for the start subset (pure Rust keeps cross-builds trivial and the binary truly self-contained). Record LAME static as a follow-up if quality/compat gaps appear.

### Resampling
- **Context**: MP3 supports only MPEG sample rates (32/44.1/48 kHz etc.); Vorbis audio in WebM can be any rate (often 44.1/48 kHz, but not guaranteed).
- **Sources Consulted**: crates.io `rubato`.
- **Findings**: `rubato` is a pure-Rust, well-maintained resampler.
- **Implications**: Decode audio → resample to 44.1 kHz stereo via `rubato` → encode with `rusty_mp3`.

### MP4 muxing in Rust
- **Context**: Requirement 3 needs WebM → MP4. Video transcode (VP9→H.264) has no mature pure-Rust encoder, so remux is the only viable subset approach.
- **Sources Consulted**: crates.io `muxide`, `oxideav-mp4`, `iso_bmff`, `mp4-core`, `filmcraft-isobmff`.
- **Findings**: `muxide` is a zero-dep progressive MP4 muxer but lists H.264/H.265/AV1/AAC/Opus — no VP8/VP9. `iso_bmff` (sans-IO box primitives) and `mp4-core` (no_std box reader/writer) allow building a small muxer with `vp08`/`vp09`/`av01` video sample entries and `Opus` (with `dOps`) or `sowt` (LPCM) audio entries.
- **Implications**: Build a thin `mp4` module on adopted box primitives. Video packets pass through untouched; Opus audio passes through; Vorbis audio is decoded to PCM and muxed as LPCM. Rejected: `muxide` (no VP9), embedding a static ffmpeg binary (breaks "single self-contained Rust binary" spirit and adds license/build weight), shelling out to `gst-launch-1.0` (violates the no-runtime-dependency requirement).

### Cross-compilation + Dagger CI
- **Context**: Requirement 6 needs one binary per platform, built locally via Dagger.
- **Sources Consulted**: rust-cross/cargo-zigbuild, dagger/rust module, Dagger Go SDK docs, cross-compilation guides (2025/2026).
- **Findings**: `cargo zigbuild --release --target <triple>` inside `ghcr.io/rust-cross/cargo-zigbuild` handles linking for `x86_64-unknown-linux-musl` (fully static), `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-pc-windows-gnu`. A Dagger module (Go SDK) can mount the repo, run the matrix, run tests/clippy, and export artifacts; `dagger call` runs it locally, same code in CI.
- **Implications**: `ci/` Dagger module with `Build` (matrix), `Test`, `Clippy` functions. Linux target uses musl for a fully static single file.

## Architecture Pattern Evaluation

| Option | Description | Strengths | Risks / Limitations | Notes |
|--------|-------------|-----------|---------------------|-------|
| Pure-Rust internal pipeline (Symphonia + rusty_mp3 + own MP4 muxer) | Demux/decode/encode/mux all in-process, pure Rust | True single binary, no runtime deps, safe Rust, easy cross-build | VP9-in-MP4 playback support varies by player; own muxer needs care | **Selected** |
| Embed static ffmpeg binary in the Rust binary | `include_bytes!` a static ffmpeg, extract at runtime, shell out | Handles every codec | Two binaries at runtime, license (GPL), large, fragile temp extraction | **Rejected — prohibited by hard constraint (Req 6.4)** |
| Shell out to gst-launch-1.0 / gst-transcoder-1.0 | Rust CLI wraps system GStreamer | Little code | Violates self-contained requirement (Req 6.1) and the no-GStreamer constraint | **Rejected — prohibited** |
| Full transcode for MP4 (VP9→H.264) | Decode video + encode H.264 | Max player compatibility | No mature pure-Rust H.264 encoder; huge scope | Out of boundary for subset |

## Design Decisions

### Decision: Pure-Rust-only media stack — no ffmpeg, libav*, GStreamer, LAME, or any C media component
- **Context**: Hard user constraint: the converter must not use ffmpeg or related components in any form — not as a runtime dependency, not statically linked, not vendored, not embedded. Encoded in Requirement 6.4 and the design Boundary Commitments.
- **Alternatives Considered**: (1) dynamically link system ffmpeg/GStreamer, (2) statically link or vendor ffmpeg/LAME, (3) embed a static ffmpeg binary in the Rust binary, (4) pure-Rust crates only.
- **Selected Approach**: Pure-Rust crates only (Symphonia, rubato, rusty_mp3, mp4-core/iso_bmff, clap, thiserror). No C compiler is involved in any build target.
- **Rationale**: Satisfies the constraint outright, keeps every cross-build (musl/apple/windows) trivial, keeps the binary truly self-contained, and avoids GPL/LGPL media codecs entirely.
- **Trade-offs**: Fewer codec options than ffmpeg (e.g., no VP9→H.264 transcode, MP4 output is remux-only); acceptable for the start subset.
- **Follow-up**: CI runs a `cargo tree` dependency audit to prove no native media crate ever enters the tree.

### Decision: Remux (not transcode) for WebM → MP4
- **Context**: Req 3 wants MP4 output; transcode is infeasible in pure Rust at this scope.
- **Alternatives Considered**: (1) VP9→H.264 transcode, (2) embed ffmpeg, (3) remux VP8/VP9/AV1 + Opus/LPCM into MP4.
- **Selected Approach**: Remux video packets unchanged into an ISO-BMFF file; Opus audio passes through, Vorbis decodes to LPCM.
- **Rationale**: Zero decode/encode of video, pure Rust, fast, satisfies "valid MP4 containing the streams".
- **Trade-offs**: Some players don't render VP9-in-MP4; mitigated by also supporting AV1 passthrough and documenting compatibility.
- **Follow-up**: If player compatibility becomes a problem, add AV1/H.264 transcode behind a later spec.

### Decision: Pure-Rust MP3 encoder (`rusty_mp3`) over static LAME
- **Context**: Req 2 needs MP3 encode; LGPL/C build complicates cross-compile and licensing.
- **Alternatives Considered**: `rusty_mp3` (Apache-2.0, pure Rust), `mp3lame-encoder` (static LAME 3.100, LGPL).
- **Selected Approach**: `rusty_mp3` CBR 192 kbps default.
- **Rationale**: Keeps the build 100% Rust → trivial musl/windows/apple cross builds, clean license, still CBR/VBR capable.
- **Trade-offs**: LAME has slightly better quality at low bitrates; acceptable for the subset.
- **Follow-up**: Benchmark only. Swapping to a C encoder (static LAME) is **prohibited** under the no-C-media-components constraint — only pure-Rust encoders may be used.

### Decision: Dagger Go-SDK module at `ci/` for local + CI builds
- **Context**: Req 6.3 requires builds via the project's CI pipeline runnable locally.
- **Alternatives Considered**: GitHub Actions YAML only, Dagger module.
- **Selected Approach**: Dagger module (`ci/dagger.json` + `main.go`) with `Build`/`Test`/`Clippy`, executed locally via `dagger call`.
- **Rationale**: Same pipeline locally and in CI; containerized toolchain (cargo-zigbuild image) → reproducible.
- **Trade-offs**: Requires a local Dagger engine (`dagger engine`); acceptable per requirement.
- **Follow-up**: Wire into hosted CI later.

## Risks & Mitigations
- **Risk**: VP8/VP9-in-MP4 playback is not universal. **Mitigation**: support AV1 passthrough too; document compatibility; error clearly on unsupported codecs.
- **Risk**: `rusty_mp3` encoder edge cases (odd sample rates/channels). **Mitigation**: always resample to 44.1 kHz stereo via `rubato` before encoding; integration tests with generated fixtures.
- **Risk**: cargo-zigbuild/apple/windows link failures in CI container. **Mitigation**: pin the `ghcr.io/rust-cross/cargo-zigbuild` image tag; keep musl for Linux to avoid glibc mismatch; fail the Dagger build on any target failure.
- **Risk**: Hand-rolled MP4 boxes subtly invalid. **Mitigation**: round-trip tests (parse our MP4 output with Symphonia's MP4 demuxer and assert streams); faststart layout.
- **Risk**: Partial output files on failure. **Mitigation**: write to `<output>.part` and atomically rename on success; delete on error (maps to Req 5.2).

## References
- [Symphonia (GitHub)](https://github.com/pdeljanov/Symphonia) — pure-Rust demux/decode; MKV/WebM + Opus/Vorbis/PCM.
- [Symphonia docs](https://pdeljanov-symphonia.mintlify.app/) — format/codec feature flags.
- [rusty_mp3 (lib.rs)](https://lib.rs/crates/rusty_mp3) — pure-Rust MP3 encoder, Apache-2.0.
- [rubato (crates.io)](https://crates.io/crates/rubato) — pure-Rust resampling.
- [iso_bmff (docs.rs)](https://docs.rs/iso-bmff/latest/iso_bmff/) and [mp4-core (GitHub)](https://github.com/WyattAu/mp4-core) — ISO-BMFF box primitives for the MP4 muxer.
- [cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild) + `ghcr.io/rust-cross/cargo-zigbuild` image — cross linking.
- [dagger/rust module](https://github.com/dagger/rust) and Dagger Go SDK docs — containerized builds runnable via `dagger call`.
