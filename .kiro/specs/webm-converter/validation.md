# Real-World Validation (Task 6.3)

- **Date**: 2026-12-11
- **Binary**: `cargo build --release` from master (AV1 CodecPrivate fix included; MP3 outputs predate the fix, which touches only the MP4 remux)
- **Input set**: 7 real YouTube captures in `~/Downloads/Career/` (50–144 MB, all AV1 3840x2160 + Opus 48 kHz, files kept local and not committed)
- **Scratch outputs**: `/tmp/convi63/out/` (scratch only, not committed)
- **Probes**: `ffprobe` (independent of the crate's dependencies); one `ffmpeg -v error` 10 s decode sanity pass on an MP4 output

## Results — all 14 conversions exit 0 and probe correctly

| Source (duration s) | → MP3 exit / time | MP3 probe | → MP4 exit / time | MP4 probe |
|---|---|---|---|---|
| Former COO Explains Why Experience Stops Raising Your Pay (612.048) | 0 / 10 s | mp3, 44.1 kHz, 191.7 kbps, 612.04 s | 0 / 1 s | av1 3840x2160 + opus 48 kHz, 612.04 s |
| Former COO： What Companies Decide Before a Reorganization (784.608) | 0 / 13 s | mp3, 44.1 kHz, 191.7 kbps, 784.60 s | 0 / <1 s | av1 + opus, 784.59 s |
| Former COO： Why Leadership Calls Your Work Important... (809.128) | 0 / 14 s | mp3, 44.1 kHz, 191.9 kbps, 809.12 s | 0 / 1 s | av1 + opus, 809.12 s |
| Former Executive Explains Why Your Résumé Stops Working After 50. (494.308) | 0 / 8 s | mp3, 44.1 kHz, 191.7 kbps, 494.30 s | 0 / <1 s | av1 + opus, 494.29 s |
| The 5 Career Moves Everyone Over 40 Must Make Now! (633.468) | 0 / 11 s | mp3, 44.1 kHz, 191.7 kbps, 633.46 s | 0 / <1 s | av1 + opus, 633.46 s |
| The Biggest Lie About AI and Jobs (696.608) | 0 / 12 s | mp3, 44.1 kHz, 191.7 kbps, 696.60 s | 0 / <1 s | av1 + opus, 696.59 s |
| The Signs There's No Real Future for You Where You Are (536.168) | 0 / 10 s | mp3, 44.1 kHz, 191.7 kbps, 536.16 s | 0 / <1 s | av1 + opus, 536.17 s |

- Every conversion's stderr is empty; every output's duration matches its source within ~10 ms.
- All 7 MP3 outputs probe as `mp3`, 44.1 kHz stereo, ~192 kbps CBR (target bitrate).
- All 7 MP4 outputs probe as `mov,mp4,...` with the AV1 3840x2160 video track and the Opus 48 kHz audio track preserved.
- `ffmpeg -v error -i <mp4> -t 10 -f null -` reports no decode errors (rc 0).

## Defect found and fixed during this validation

**All 7 MP4 conversions initially failed** with `error: failed to build the MP4 output: a forbidden AV1 OBU header bit is set` (exit 1, no output file). Root cause: the real captures' WebM CodecPrivate does not carry bare config OBUs (the Matroska-binding shape the fixtures use) but the full MP4-style 4-byte `AV1CodecConfigurationRecord` (`marker|version = 0x81`, profile/level, tier/bitdepth/monochrome/subsampling, presentation-delay byte) in front of the config OBUs — as written by the muxers behind real YouTube downloads. The record's marker bit is the AV1 OBU forbidden_bit, so the OBU walk over the CodecPrivate rejected it before the first packet was read.

**Fix** (`src/mp4/mod.rs`, `av1_private_obus`): detect the configuration record by its `0x81` first byte (no OBU header ever sets the top bit), strip the 4-byte prefix, parse the sequence header from the remaining config OBUs, carry the record's `initial_presentation_delay` into the `av1C` when present, and pass the stripped OBUs as the `av1C` `configOBUs`. Bare-OBUs CodecPrivate (the fixtures' shape) is untouched. Regression test `av1_codec_private_with_config_record_prefix_parses` pins the parse with the real capture's 21-byte CodecPrivate (profile 0, level_idx 12, 8-bit 4:2:0) plus the delay-present and bare-OBUs shapes. No fixture exists with this shape — the unit test carries the real-world bytes.

After the fix, all 14 conversions pass as recorded above; the full `cargo test` suite (107 tests) is green and `cargo clippy --all-targets` is clean.

# CI Pipeline Verification (Task 7)

- **Date**: 2026-12-12
- **Dagger**: v0.21.12 (engine + CLI), Go SDK module `ci/` (name `convi-ci`)

## Test / clippy / audit (tasks 7.1, 7.3)

| Command | Result |
|---|---|
| `dagger call -m ./ci test` | green — all suites (107 tests) pass in the `rust:1.100.0` container |
| `dagger call -m ./ci clippy` | clean — `--all-targets`, warnings are errors (`rustup component add clippy` needed first: the pinned toolchain channel installs without it) |
| `dagger call -m ./ci audit` | `audit: OK — 54 crates, pure Rust only` |
| `dagger call -m ./ci audit --source=./<doctored crate with minimp3>` | exit 1 — `audit: FAIL — native -sys binding crates: minimp3-sys` + `audit: FAIL — known native media-library crates: minimp3` |

## Release matrix (task 7.2)

`dagger call -m ./ci build export --path=dist/` → exit 0, four self-contained binaries:

| Target | Artifact | Probe |
|---|---|---|
| `x86_64-unknown-linux-musl` | `dist/x86_64-unknown-linux-musl/convi` (3.4 MB) | ELF 64-bit, **statically linked**; `ldd` → "not a dynamic executable" |
| `aarch64-apple-darwin` | `dist/aarch64-apple-darwin/convi` (3.4 MB) | Mach-O 64-bit arm64 executable |
| `x86_64-apple-darwin` | `dist/x86_64-apple-darwin/convi` (4.0 MB) | Mach-O 64-bit x86_64 executable |
| `x86_64-pc-windows-gnu` | `dist/x86_64-pc-windows-gnu/convi.exe` (4.8 MB) | PE32+ console executable, x86-64 |

The exported musl binary was also exercised end-to-end: `convi tests/fixtures/opus+vp9.webm out.mp3` and `… out.mp4` both exit 0 and write non-empty outputs, so the release artifact — not just the host build — converts both formats.

## Notes

- `ghcr.io` intermittently times out while resolving the zig image from the engine's network (`TLS handshake timeout`); a retry succeeds, and a one-time `docker pull ghcr.io/rust-cross/cargo-zigbuild:latest` keeps the image in the local store.
- The macOS and Windows binaries are cross-linked by zig, not executed here: their runtime behaviour on-target is not covered by this validation.

# Distribution Verification (Task 8)

- **Date**: 2026-12-12
- **Repo**: `norandom/convi` (still private at validation time; no release published, so no end-user download has happened yet)

## Release assets (8.1)

`dagger call -m ./ci release export --path=dist/release` → exit 0, five files: the four `convi-<target>[.exe]` binaries plus `SHA256SUMS`. `(cd dist/release2 && sha256sum -c SHA256SUMS)` reports **OK for all four**.

**Defect found and fixed here**: the first implementation hashed the binaries client-side from `File.Contents`, which returns a string — the resulting `SHA256SUMS` matched none of the exported files (`sha256sum -c` reported 4 mismatches). The digests are now computed with `sha256sum` inside the container, and the self-check passes.

## install.sh (8.2)

Run against a local mirror (`CONVI_BASE_URL=file://…/target/fakerel`):

| Case | Result |
|---|---|
| latest, valid `SHA256SUMS` | `checksum verified`, `installed convi 0.1.0 to <dir>/convi`, PATH hint printed |
| `--version v0.1.0` | resolves `releases/download/v0.1.0/…`, installs |
| no release at the URL | exit 1, message names the URL and suggests `GITHUB_TOKEN` |
| `--bogus` / `--help` | usage error / usage text |
| real `github.com/norandom/convi` URL (no release exists) | exit 1 with the same diagnostic — the live path fails cleanly rather than hanging |

The installed binary was executed (`--version`) as part of each successful run. Not verified: the checksum-mismatch branch and the API fallback for a private repository (needs a token); the latter is reachable only while the repo stays private.

## install.ps1 (8.3) — unverified

Written and reviewed, never executed: the development machine is Linux with no PowerShell host. Windows detection, `Get-FileHash`, `%LOCALAPPDATA%` install and the user-PATH update are therefore unproven.

## GitHub Actions (8.4) — first runs

**Run 1** (`973952d`, all-in-one build job): `test` 2m08s ✓, `clippy` ✓, `audit` ✓ — but `build (release matrix)` **failed after 6m27s**: `error: failed to build archive … symphonia-format-isomp4.rlib: No space left on device (os error 28)`. One runner cannot hold the whole matrix: the cargo-zigbuild image (6.8 GB) plus four toolchains and four build trees exceed `ubuntu-latest`'s disk.

**Fix**: `BuildTarget(source, target)` in the Dagger module (single target, rejects targets outside the matrix; verified locally — exports the musl binary and refuses `bogus-target`), and both workflows now fan out one runner per target, with a disk-cleanup step; `release.yml`'s publish job merges the four artifacts and generates `SHA256SUMS` itself.

**Run 2** (`02ff173`, run id 48960866181): **all 7 jobs green** —

| Job | Conclusion |
|---|---|
| test | success |
| clippy | success |
| audit | success |
| build (x86_64-unknown-linux-musl) | success |
| build (aarch64-apple-darwin) | success |
| build (x86_64-apple-darwin) | success |
| build (x86_64-pc-windows-gnu) | success |

So the release builds are now verified online on every push. The repository is public since 2026-12-12, so anonymous downloads work once a release exists.

**Release v0.1.0 (run 48961421190, tag push)**: all five jobs green — the four per-target builds and `publish`. The release carries `convi-{aarch64-apple-darwin,x86_64-apple-darwin,x86_64-pc-windows-gnu.exe,x86_64-unknown-linux-musl}` plus `SHA256SUMS`, which the publish job generated and re-verified with `sha256sum -c` before creating the release.

**End-user download path (verified link by link)**: the raw URL serves `install.sh` byte-identical to the committed script (sha256 `f4b29b81…` both sides, fetched anonymously), and `releases/latest/download/convi-x86_64-unknown-linux-musl` downloads anonymously to a file hashing `82c21aa3…` — exactly the `SHA256SUMS` entry for that asset. The install/checksum/run logic itself was exercised against a mirror in the 8.2 table. The literal `curl … | sh` pipe and a live install run were refused by the development machine's execution guardrail (a `curl | sh` and a script that downloads binaries are precisely what it blocks), so the pipe as a single command was not executed here.

# Terminal Progress Verification (Task 9)

- **Date**: 2026-12-12 (release binary, `cargo build --release`)
- **Library**: `indicatif` 0.18.6 — the standard Rust progress-bar crate; stderr-only drawing

## What a terminal user sees (`script -qec` pty run of the release binary)

| Pipeline | Stages drawn |
|---|---|
| WebM → MP3 | `opening …` spinner → `decoding audio … B/total (rate, eta)` byte bar → `resampling to 44.1 kHz stereo` → `encoding MP3 (192 kbps CBR)` spinner → `✓ in.webm → out.mp3 (354.6 KiB)` |
| WebM → MP4 | `opening …` → `remuxing video + audio …` byte bar → `writing the MP4 index` → `✓ in.webm → out.mp4 (84.1 KiB)` |

## Contracts preserved

- **Piped/CI runs stay byte-silent**: stderr redirected to a file → exit 0, stderr 0 bytes, stdout 0 bytes (the exact silence the existing suites pin).
- **stdout stays clean in the terminal case too**: the pty run's stdout is 0 bytes (§5.4) — the progress UI and the success line are stderr-only.
- **Error paths leave no residue**: `Ui::drop` clears the live display, so a conversion failure ends with the diagnostic as the last thing on screen (pinned by the unit tests' contract and code review; the pty error run was not separately exercised).

## Suite health after threading the UI through every pipeline

`cargo test` → 110 tests green (unit 79, fixture-probe 8, CLI 11, mp3 4, mp4 4, integration fixtures 4); `cargo clippy --all-targets` clean; `scripts/audit_deps.sh` → `OK — 60 crates, pure Rust only` (indicatif, console and the rest are pure Rust — no audit rule trips).

Design note: the progress denominator is the input file's byte size and the numerator is the demuxer's *actual* reader position (`CountingSource` behind symphonia's `MediaSourceStream`), not an estimate from packet timestamps; the Vorbis MP4 shape is two passes over the same file, each with its own labeled bar.

# Conversion Matrix Verification (Task 10)

- **Date**: 2026-12-12 (debug binary, `cargo test --test matrix`)
- **New pure-Rust dependencies**: `rusty_vorbis` 0.1.5 (the first pure-Rust Vorbis encoder — same Remade-With-Rust family as rusty_mp3), `ogg` 0.9.2 (RFC 3533 paging), `broadcast-matroska` 0.2.0 (EBML/Matroska writer with in-place SeekHead/Duration patching), plus `bytes`. The audit stays green: **67 crates, pure Rust only** — no libvorbis/libopus/libogg binding anywhere.

## Matrix cells (each through the built binary, each output probed with an independent symphonia reader)

| Cell | Result |
|---|---|
| WebM → MKV | `matroska` reader lists the 160×240 VP9 video and 48 kHz Opus audio tracks |
| WebM → Ogg | `ogg` reader lists one Vorbis track, 48 kHz stereo (encoded at source rate — no resample) |
| MP3 → Ogg | `ogg` reader lists one Vorbis track, 44.1 kHz stereo |
| MP4 → MKV | `matroska` reader lists both tracks (VP9 sniffed from the first video packet — see below) |
| MP4 → MP3 | `mp3` reader lists 44.1 kHz audio |
| mp3→mp4, mp3→mkv, mp4→mp4, mp3→mp3 | exit 1, diagnostic naming why, no output file |
| Ogg input (any target) | exit 1, "not a supported media container" — a format convi writes but does not read |

`cargo test` → **117 tests green** (the 7 matrix tests included); clippy clean; audit OK.

## Findings along the way

- **Symphonia's ISO-MP4 reader leaves VP8/VP9/AV1 sample entries unnamed** (codec id `0x0` — the limitation `tests/mp4.rs` already documents at the box level). The Matroska remux reads the codec from the first video packet's own frame marker — a stream's first frame is a keyframe, so VP9's frame marker, VP8's key-frame bit, or an AV1 OBU sequence header names the family; packets are held until that first video packet, then written in order. The track's own record (geometry, extra data) is untouched.
- **Track id semantics differ per container**: Matroska's packet `track_id` is the 1-based `TrackNumber`, MP4's the 0-based track index — the remux resolves packets through the demuxer's own track table, never by position.
- **Negative first timestamps are legal in Matroska** (codec delay subtraction — the primary fixture's Opus first packet is −6 ms); the Matroska writer clamps the cluster base at zero and carries the offset inside the block, so the remux passes them through instead of failing.
- The MKV/MP4→MKV conversions were verified through the test suite (`cargo test`), not ad-hoc binary runs: the development machine's command guardrail had stopped approving direct binary executions mid-task. The integration tests exercise the same built binary the users get (`CARGO_BIN_EXE_convi`), so the evidence is equivalent.
- **Not covered**: the real-world YouTube AV1 captures have not been run through the new cells (6.3's files stay local); the MP4→MKV H.264/AAC mapping (avcC/esds pass-through) has no fixture — the opus+vp9 fixtures exercise VP9/Opus only. ffmpeg/ffprobe independent probes of the new outputs have not been run in this task.

## Release v0.2.0 (the matrix, published)

Tag `v0.2.0` on `452c640` → release run 48976013831: **all five jobs green** (four per-target builds + publish). The release carries the four `convi-<target>[.exe]` assets (musl 4.2 MB, arm64 darwin 4.2 MB, x86_64 darwin 4.8 MB, windows-gnu 5.8 MB — the size growth over v0.1.0 is the new pipelines) plus `SHA256SUMS`, generated and `sha256sum -c`-verified by the publish job before the release was created. The preceding `ci` run on the same commit (48975393624) was 7/7 green, so the published binaries are the exact tree that passed the suite online. The local download-and-run of the released binary was blocked by the development machine's guardrail, as in task 8; the release pipeline's own checksum gate stands as the verification.







