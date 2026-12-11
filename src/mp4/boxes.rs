//! ISO-BMFF box writing for the MP4 output of `convi` (task 4.1;
//! requirements.md §3.1 — the box layer that carries the video stream,
//! design.md "Components and Interfaces" — Mp4Muxer's box writers).
//!
//! This module is the MP4 side of the muxer's bottom half: pure,
//! **data-driven** functions that build ISO-BMFF boxes as
//! [`mp4_core::Box_`] trees, ready for [`Box_::to_bytes`], which
//! serializes recursively and always recomputes every box size from
//! its content (mp4-core `container.rs`: "a tree built by hand cannot
//! carry a stale length"). Track state, sample interleaving, and the
//! faststart layout are task 4.2's `mp4/mod.rs` remux logic; nothing
//! here accumulates samples or owns a writer.
//!
//! # Wire formats implemented
//!
//! | Boxes | Source |
//! |---|---|
//! | `ftyp`, `moov`/`mvhd`, `trak`/`tkhd`, `mdia`/`mdhd`/`hdlr`, `minf`/`vmhd`/`smhd`/`dinf`/`dref`, `stbl`/`stsd`/`stts`/`stss`/`stsc`/`stsz`/`stco`, `mdat` | ISO/IEC 14496-12 (ISO base media file format), §4.2 (File Type Box), §8.2-8.5 |
//! | `vp08`/`vp09` sample entries + `vpcC` | VP Codec ISO Media File Format Binding v1.1 (2023-11-01), webmproject/vp9-dash — `vpcC` is a full box, version 1, with a 6-byte `VPCodecConfigurationRecord` and a 2-byte `codecInitializationDataSize` that MUST be 0 for VP8/VP9 |
//! | `av01` sample entry + `av1C` | AOM "AV1 Codec ISO Media File Format Binding" v1.2.0 — `av1C` carries the 4-byte `AV1CodecConfigurationRecord` prefix plus the sequence-header config OBUs |
//! | `Opus` sample entry + `dOps` | opus-codec.org "Encapsulation of Opus in ISO Base Media File Format" §4.3 — `dOps` is a plain box (not a full box) whose fields mirror the RFC 6716 OpusHead fields, stored big-endian |
//! | `sowt` sample entry | QuickTime's 16-bit little-endian PCM audio sample entry (AudioSampleEntry, no child boxes) — the LPCM target design.md picks for Vorbis audio (technology stack: "Opus/LPCM") |
//!
//! All multi-byte fields are big-endian unless the source says
//! otherwise (the only little-endian input in the crate is the WebM
//! OpusHead packet [`OpusHead::from_opus_head_packet`] reads; RFC 6716
//! §5.1.2).
//!
//! # Errors
//!
//! Every builder returns [`Result`] and folds its failures into the
//! crate-wide vocabulary as [`ConviError::Mux`] (task 1.4's rule:
//! later tasks reuse variants rather than adding new ones) — the
//! mp4-core `leaf` constructor is fallible, and the parsers/writers
//! validate their inputs where a source makes a normative "MUST"
//! statement (for example: VP8's `vpcC` profile, dOps' version, an
//! OpusHead's magic and version).

use crate::error::ConviError;
use mp4_core::fields::{push_u16, push_u32};
use mp4_core::{Box_, BoxType, Mp4Error, container, leaf};

/// Fold an mp4-core construction failure into the crate's error
/// vocabulary as a mux failure (task 1.4's rule: this layer reuses
/// `ConviError::Mux` rather than adding variants).
fn mux_error(context: &'static str, source: Mp4Error) -> ConviError {
    ConviError::Mux {
        detail: format!("{context}: {source}"),
    }
}

/// Reject an input a source makes a normative statement about — the
/// one way this layer fails besides mp4-core's own construction.
fn mux_invalid(detail: String) -> ConviError {
    ConviError::Mux { detail }
}

/// The 3×3 unity transformation matrix every `mvhd` and `tkhd`
/// declares (ISO/IEC 14496-12 §6.2, template values).
const UNITY_MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// The 4-byte full-box header this layer writes everywhere: version 0
/// and zero flags, except where a source pins different values
/// (`vpcC` version 1, `vmhd` flags 1, `dref`'s `url ` entry flags 1).
const FULL_BOX_V0: [u8; 4] = [0, 0, 0, 0];

// ===== top-level boxes ===============================================

/// The `ftyp` box: what the file declares itself to be (ISO/IEC
/// 14496-12 §4.2). The major brand is the reader's first hint, and the
/// compatible-brands list is additive: the Opus-in-ISOBMFF spec
/// requires the `iso2` brand for any file with an Opus track (roll
/// groups), so an Opus file passes `["isom", "iso2", "mp42"]`.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload (its `leaf`
/// constructor is fallible by design).
pub fn ftyp_box(major: BoxType, minor: u32, compatible: &[BoxType]) -> Result<Box_, ConviError> {
    let file_type = mp4_core::FileType {
        major_brand: major,
        minor_version: minor,
        compatible_brands: compatible.to_vec(),
    };
    leaf(*b"ftyp", file_type.to_payload()).map_err(|e| mux_error("writing the ftyp box", e))
}

/// The `mdat` box: the file's media payload, in this crate a
/// progressive file's one media region task 4.2 interleaves samples
/// into. The payload moves verbatim; no 64-bit `largesize` form is
/// needed while a file stays under 4 GiB (a 150 MB recording is the
/// task 6.3 ceiling).
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn mdat_box(payload: Vec<u8>) -> Result<Box_, ConviError> {
    leaf(*b"mdat", payload).map_err(|e| mux_error("writing the mdat box", e))
}

/// The `moov` box: the movie header followed by one `trak` per track
/// (ISO/IEC 14496-12 §8.1). A pure assembly of already-built boxes —
/// the track *policy* (at least one video track, codec support) is
/// task 4.2's remux logic, not this layer's.
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn moov_box(mvhd: Box_, traks: Vec<Box_>) -> Result<Box_, ConviError> {
    let mut children = Vec::with_capacity(1 + traks.len());
    children.push(mvhd);
    children.extend(traks);
    Ok(container(*b"moov", children))
}

/// One `trak` box: its `tkhd` and `mdia` (ISO/IEC 14496-12 §8.3).
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn trak_box(tkhd: Box_, mdia: Box_) -> Result<Box_, ConviError> {
    Ok(container(*b"trak", vec![tkhd, mdia]))
}

/// One `trak` box carrying an edit list: `tkhd`, then the `edts`
/// wrapping the edit list, then `mdia` (ISO/IEC 14496-12 §8.3.1:
/// "[edts] if present, ... it shall be before the Media Box") — the
/// assembly task 4.2 needs for the Opus pre-skip edit list, which
/// [`trak_box`](fn@trak_box) cannot express.
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn trak_box_with_edits(tkhd: Box_, edts: Box_, mdia: Box_) -> Result<Box_, ConviError> {
    Ok(container(*b"trak", vec![tkhd, edts, mdia]))
}

/// One `edts` Edit Box: the container whose single meaningful child
/// is the `elst` Edit List Box (ISO/IEC 14496-12 §8.6.5) — pure
/// assembly of the box the Opus-in-ISOBMFF spec's edit-list
/// requirement (§"Edit Lists": "the Edit Box and the Edit List Box
/// shall be present") hangs off.
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn edts_box(elst: Box_) -> Result<Box_, ConviError> {
    Ok(container(*b"edts", vec![elst]))
}

/// One `elst` Edit List Box entry: how long the edit segment plays in
/// the *movie* timescale (`segment_duration`), and where inside the
/// media it starts, in the *media* timescale (`media_time`). The
/// media rate is fixed at 1.0 — this crate writes no time-stretched
/// or reversed edits, so the two rate fields are template constants
/// rather than parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    /// The edit segment's duration, in the movie (`mvhd`) timescale.
    pub segment_duration: u32,
    /// The media time the edit segment starts at, in the track's
    /// (`mdhd`) timescale. A **positive** value skips that much media
    /// before playback — the form the Opus pre-skip trim takes (the
    /// priming samples *are* in the media, so playback begins after
    /// them); a negative value would insert silence for priming the
    /// media doesn't carry, which this crate never needs.
    pub media_time: i32,
}

/// The `elst` Edit List Box, version 0 (ISO/IEC 14496-12 §8.6.6): one
/// entry per edit segment, each `segment_duration` (u32, movie
/// timescale), `media_time` (i32, media timescale), then the media
/// rate as 16.16 fixed point (1.0). Version 0's 32-bit fields are
/// exact for every file this crate can write — the `stco`-over-
/// `co64` reasoning of task 4.1 applies unchanged (a version-1 box
/// would only be needed past 4 GiB of *movie timescale units*).
///
/// The Opus-in-ISOBMFF spec makes the edit list the mechanism that
/// trims an Opus track's pre-skip priming (the `dOps` PreSkip field
/// is informative; the spec's example values are
/// `media_time = 312`, the pre-skip, positive) — task 4.2's Opus
/// tracks carry exactly one such entry.
///
/// # Errors
///
/// [`ConviError::Mux`] on an entry-count overflow or a refused
/// payload.
pub fn elst_box(edits: &[Edit]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(8 + edits.len() * 12);
    payload.extend_from_slice(&FULL_BOX_V0);
    let count =
        u32::try_from(edits.len()).map_err(|_| mux_invalid("too many elst entries".to_owned()))?;
    push_u32(&mut payload, count);
    for edit in edits {
        push_u32(&mut payload, edit.segment_duration);
        // The media_time's two's-complement bit pattern is the
        // field's content; the media rate is the fixed 1.0.
        push_u32(&mut payload, edit.media_time as u32);
        push_u16(&mut payload, 1); // media_rate_integer
        push_u16(&mut payload, 0); // media_rate_fraction
    }
    leaf(*b"elst", payload).map_err(|e| mux_error("writing the elst box", e))
}

/// One `mdia` box: media header, handler, and media information
/// (ISO/IEC 14496-12 §8.4.1).
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn mdia_box(mdhd: Box_, hdlr: Box_, minf: Box_) -> Result<Box_, ConviError> {
    Ok(container(*b"mdia", vec![mdhd, hdlr, minf]))
}

/// One `minf` box: the media header box (`vmhd` for video, `smhd` for
/// audio), the mandatory `dinf`, and the `stbl` (ISO/IEC 14496-12
/// §8.4.2 — all three are required). The data information box is
/// fixed content for this crate, so it is written here rather than
/// threaded through as a parameter.
///
/// # Errors
///
/// [`ConviError::Mux`] if the embedded `dinf` cannot be built.
pub fn minf_box(media_header: Box_, stbl: Box_) -> Result<Box_, ConviError> {
    Ok(container(*b"minf", vec![media_header, dinf_box()?, stbl]))
}

/// One `stbl` box wrapping the sample-description and sample-table
/// boxes (ISO/IEC 14496-12 §8.5). The table boxes are passed in so
/// task 4.2 can add `stss` for video keyframe indexes and omit it
/// for audio.
///
/// # Errors
///
/// [`ConviError::Mux`] if assembly fails.
pub fn stbl_box(tables: Vec<Box_>) -> Result<Box_, ConviError> {
    Ok(container(*b"stbl", tables))
}

// ===== header boxes ==================================================

/// The `mvhd` movie header, version 0 (ISO/IEC 14496-12 §8.2.1).
///
/// `duration` is in `timescale` units; `next_track_id` must be one
/// larger than the highest track ID any `trak` uses, which task 4.2
/// supplies when it hands out IDs. Creation/modification times are
/// zero — the ISO spec allows it and reproducible output is worth
/// more than wall-clock stamps.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn mvhd_box(timescale: u32, duration: u32, next_track_id: u32) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(100);
    payload.extend_from_slice(&FULL_BOX_V0);
    push_u32(&mut payload, 0); // creation_time
    push_u32(&mut payload, 0); // modification_time
    push_u32(&mut payload, timescale);
    push_u32(&mut payload, duration);
    push_u32(&mut payload, 0x0001_0000); // rate: 1.0 as 16.16
    push_u16(&mut payload, 0x0100); // volume: 1.0 as 8.8
    payload.extend_from_slice(&[0; 2]); // reserved
    payload.extend_from_slice(&[0; 8]); // reserved (2 × u32)
    for value in UNITY_MATRIX {
        push_u32(&mut payload, value);
    }
    payload.extend_from_slice(&[0; 24]); // pre_defined[6]
    push_u32(&mut payload, next_track_id);
    leaf(*b"mvhd", payload).map_err(|e| mux_error("writing the mvhd box", e))
}

/// What a `tkhd` describes, since video and audio tracks differ in
/// exactly two template fields: the volume (audio: 0x0100, the spec
/// template; video: 0) and the presentation size (video: width and
/// height as 16.16 fixed point; audio: none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    /// A video track, carrying its display size in pixels.
    Video {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
    },
    /// An audio track.
    Audio,
}

/// The `tkhd` track header, version 0, with the flags enabled |
/// in_movie (ISO/IEC 14496-12 §8.3.1: both are needed for a track
/// that plays in the presentation; mp4-core's `TrackHeader::parse`
/// exposes exactly these). `duration` is in the *movie* timescale —
/// the unit `mvhd`'s `timescale` defines, not the track's own.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn tkhd_box(track_id: u32, duration: u32, kind: TrackKind) -> Result<Box_, ConviError> {
    let (volume, width, height) = match kind {
        TrackKind::Video { width, height } => {
            (0u16, u32::from(width) << 16, u32::from(height) << 16)
        }
        TrackKind::Audio => (0x0100u16, 0, 0),
    };
    let mut payload = Vec::with_capacity(84);
    payload.extend_from_slice(&[0, 0, 0, 0x03]); // version 0, flags: enabled | in_movie
    push_u32(&mut payload, 0); // creation_time
    push_u32(&mut payload, 0); // modification_time
    push_u32(&mut payload, track_id);
    push_u32(&mut payload, 0); // reserved
    push_u32(&mut payload, duration);
    payload.extend_from_slice(&[0; 8]); // reserved (2 × u32)
    push_u16(&mut payload, 0); // layer
    push_u16(&mut payload, 0); // alternate_group
    push_u16(&mut payload, volume);
    push_u16(&mut payload, 0); // reserved
    for value in UNITY_MATRIX {
        push_u32(&mut payload, value);
    }
    push_u32(&mut payload, width);
    push_u32(&mut payload, height);
    leaf(*b"tkhd", payload).map_err(|e| mux_error("writing the tkhd box", e))
}

/// The `mdhd` media header, version 0 (ISO/IEC 14496-12 §8.4.2):
/// the track's own timescale and duration in that unit. For an Opus
/// track the Opus-in-ISOBMFF spec pins this timescale to 48 000; a
/// video track conventionally uses 90 000 or the frame rate × 1000.
/// The language is the packed 'und' (undefined) code mp4-core's own
/// `MediaHeader::to_payload` writes — WebM carries no language to
/// copy.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn mdhd_box(timescale: u32, duration: u32) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(&FULL_BOX_V0);
    push_u32(&mut payload, 0); // creation_time
    push_u32(&mut payload, 0); // modification_time
    push_u32(&mut payload, timescale);
    push_u32(&mut payload, duration);
    push_u16(&mut payload, 0x55C4); // language 'und', packed 5-5-5
    push_u16(&mut payload, 0); // pre_defined
    leaf(*b"mdhd", payload).map_err(|e| mux_error("writing the mdhd box", e))
}

/// The `hdlr` handler box declaring `vide` or `soun` (ISO/IEC
/// 14496-12 §8.4.3) — the field every demuxer keys track media type
/// off. The name is the minimal valid one: a single null terminator
/// for an empty string (§8.4.3: name is a null-terminated string);
/// nothing displays it, and a constant keeps the output reproducible.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn hdlr_box(handler_type: BoxType) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(25);
    payload.extend_from_slice(&FULL_BOX_V0);
    push_u32(&mut payload, 0); // pre_defined
    payload.extend_from_slice(&handler_type);
    payload.extend_from_slice(&[0; 12]); // reserved (3 × u32)
    payload.push(0); // name: empty, null-terminated
    leaf(*b"hdlr", payload).map_err(|e| mux_error("writing the hdlr box", e))
}

/// The `vmhd` video media header (ISO/IEC 14496-12 §12.1.2): full
/// box version 0 with flags 1, graphicsmode 0 (copy), opcolor {0, 0,
/// 0} — every field a template constant.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn vmhd_box() -> Result<Box_, ConviError> {
    let payload = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    leaf(*b"vmhd", payload).map_err(|e| mux_error("writing the vmhd box", e))
}

/// The `smhd` sound media header (ISO/IEC 14496-12 §12.2.2): full box
/// version 0, balance 0 (center), reserved 0. The Opus-in-ISOBMFF
/// spec requires the Sound Media Header Box in every Opus track's
/// `minf` (§4.2: "The Media Information Box shall contain the Sound
/// Media Header Box").
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
pub fn smhd_box() -> Result<Box_, ConviError> {
    let payload = vec![0; 8];
    leaf(*b"smhd", payload).map_err(|e| mux_error("writing the smhd box", e))
}

/// The `dinf`/`dref` pair (ISO/IEC 14496-12 §8.7): one data reference
/// whose single `url ` entry carries flags 1 — "the data is in this
/// file" — which is the only form a self-contained remux can take,
/// since every sample lives in this file's `mdat`.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses either payload.
pub fn dinf_box() -> Result<Box_, ConviError> {
    let url = leaf(*b"url ", vec![0, 0, 0, 1])
        .map_err(|e| mux_error("writing the url data reference", e))?;
    let mut dref_payload = Vec::with_capacity(20);
    dref_payload.extend_from_slice(&FULL_BOX_V0);
    push_u32(&mut dref_payload, 1); // entry_count
    dref_payload.extend_from_slice(&url.to_bytes());
    let dref = leaf(*b"dref", dref_payload).map_err(|e| mux_error("writing the dref box", e))?;
    Ok(container(*b"dinf", vec![dref]))
}

// ===== sample table boxes ===========================================

/// The `stsd` sample description box (ISO/IEC 14496-12 §8.5.2): full
/// box version 0, the entry count, then the sample entries.
///
/// mp4-core's `full_box_container_box` zero-fills the prefix, which
/// would declare *zero* entries and hide every sample entry from a
/// demuxer; this layer writes the true count, and mp4-core's parser
/// (which skips the prefix by `stsd`'s full-box header length) still
/// descends to the children.
///
/// # Errors
///
/// [`ConviError::Mux`] if the entry count overflows a `u32` (more
/// than ~4 billion entries) or mp4-core refuses the payload.
pub fn stsd_box(entries: Vec<Box_>) -> Result<Box_, ConviError> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&FULL_BOX_V0);
    let count = u32::try_from(entries.len())
        .map_err(|_| mux_invalid("too many sample entries for one stsd box".to_owned()))?;
    push_u32(&mut payload, count);
    for entry in &entries {
        payload.extend_from_slice(&entry.to_bytes());
    }
    leaf(*b"stsd", payload).map_err(|e| mux_error("writing the stsd box", e))
}

/// The `stts` time-to-sample box (ISO/IEC 14496-12 §8.6.1.2): runs of
/// `(sample_count, sample_delta)` pairs, where `sample_delta` is in
/// the track's `mdhd` timescale. Symphonia's ISO-BMFF demuxer takes a
/// non-fragmented track's whole duration from this box, so a remux
/// must always emit it.
///
/// # Errors
///
/// [`ConviError::Mux`] on a count overflow or a refused payload.
pub fn stts_box(runs: &[(u32, u32)]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(8 + runs.len() * 8);
    payload.extend_from_slice(&FULL_BOX_V0);
    let count =
        u32::try_from(runs.len()).map_err(|_| mux_invalid("too many stts runs".to_owned()))?;
    push_u32(&mut payload, count);
    for (sample_count, sample_delta) in runs {
        push_u32(&mut payload, *sample_count);
        push_u32(&mut payload, *sample_delta);
    }
    leaf(*b"stts", payload).map_err(|e| mux_error("writing the stts box", e))
}

/// The `stss` sync sample box (ISO/IEC 14496-12 §8.6.2): the 1-based
/// sample numbers of a video track's keyframes. Absent, every sample
/// reads as a sync sample — which is wrong for VP8/VP9/AV1
/// remuxes, so task 4.2 always emits it for video.
///
/// # Errors
///
/// [`ConviError::Mux`] on a count overflow or a refused payload.
pub fn stss_box(sync_samples: &[u32]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(8 + sync_samples.len() * 4);
    payload.extend_from_slice(&FULL_BOX_V0);
    let count = u32::try_from(sync_samples.len())
        .map_err(|_| mux_invalid("too many stss entries".to_owned()))?;
    push_u32(&mut payload, count);
    for sample_number in sync_samples {
        push_u32(&mut payload, *sample_number);
    }
    leaf(*b"stss", payload).map_err(|e| mux_error("writing the stss box", e))
}

/// The `stsc` sample-to-chunk box (ISO/IEC 14496-12 §8.7.3): runs of
/// `(first_chunk, samples_per_chunk, sample_description_index)`.
/// `first_chunk` is **1-based** and `sample_description_index` is
/// **1-based** (the first stsd entry is index 1) — the two off-by-one
/// hazards of the box, both the caller's to honor.
///
/// # Errors
///
/// [`ConviError::Mux`] on a count overflow or a refused payload.
pub fn stsc_box(entries: &[(u32, u32, u32)]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(8 + entries.len() * 12);
    payload.extend_from_slice(&FULL_BOX_V0);
    let count = u32::try_from(entries.len())
        .map_err(|_| mux_invalid("too many stsc entries".to_owned()))?;
    push_u32(&mut payload, count);
    for (first_chunk, samples_per_chunk, description_index) in entries {
        push_u32(&mut payload, *first_chunk);
        push_u32(&mut payload, *samples_per_chunk);
        push_u32(&mut payload, *description_index);
    }
    leaf(*b"stsc", payload).map_err(|e| mux_error("writing the stsc box", e))
}

/// The `stsz` sample size box (ISO/IEC 14496-12 §8.7.3.2) in its
/// per-sample form: `sample_size` 0, then one explicit size per
/// sample. The uniform-size form saves 4 bytes per sample for
/// constant-size audio, but a remux of WebM packets sees arbitrary
/// sizes, so one form keeps the writer honest.
///
/// # Errors
///
/// [`ConviError::Mux`] on a count overflow or a refused payload.
pub fn stsz_box(sample_sizes: &[u32]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(12 + sample_sizes.len() * 4);
    payload.extend_from_slice(&FULL_BOX_V0);
    push_u32(&mut payload, 0); // sample_size: 0 — per-sample sizes follow
    let count = u32::try_from(sample_sizes.len())
        .map_err(|_| mux_invalid("too many stsz entries".to_owned()))?;
    push_u32(&mut payload, count);
    for size in sample_sizes {
        push_u32(&mut payload, *size);
    }
    leaf(*b"stsz", payload).map_err(|e| mux_error("writing the stsz box", e))
}

/// The `stco` chunk offset box (ISO/IEC 14496-12 §8.7.5): absolute
/// file offsets of each chunk's first byte. The 64-bit `co64` form
/// exists for files past 4 GiB; this crate's outputs stay below it
/// (task 6.3's real-world ceiling is 150 MB of input media).
///
/// # Errors
///
/// [`ConviError::Mux`] on a count overflow or a refused payload.
pub fn stco_box(chunk_offsets: &[u32]) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(8 + chunk_offsets.len() * 4);
    payload.extend_from_slice(&FULL_BOX_V0);
    let count = u32::try_from(chunk_offsets.len())
        .map_err(|_| mux_invalid("too many stco entries".to_owned()))?;
    push_u32(&mut payload, count);
    for offset in chunk_offsets {
        push_u32(&mut payload, *offset);
    }
    leaf(*b"stco", payload).map_err(|e| mux_error("writing the stco box", e))
}

// ===== video codec configuration =====================================

/// The VP codec configuration a `vpcC` box carries (VP Codec ISO
/// Media File Format Binding v1.1, 2023-11-01). WebM gives the remux
/// only the profile and level (the VP9 CodecPrivate is exactly those
/// two bytes); the color fields are properties the container asserts
/// about the stream, so the constructors below document this crate's
/// chosen defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VpConfig {
    /// The VP codec profile; 0-3, and MUST match the stream. VP8 only
    /// supports 0 (binding: "Note: VP8 only supports a profile value
    /// of 0").
    pub profile: u8,
    /// A level from the binding's table (10 = 1.0 … 62 = 6.2).
    pub level: u8,
    /// Bit depth of the luma and color components: 8, 10, or 12.
    pub bit_depth: u8,
    /// Chroma subsampling: 0 = 4:2:0 vertical, 1 = 4:2:0 colocated
    /// with luma (0,0), 2 = 4:2:2, 3 = 4:4:4 (binding table).
    pub chroma_subsampling: u8,
    /// 0 = legal range, 1 = full range.
    pub full_range: bool,
    /// Colour primaries (ISO/IEC 23001-8; 1 = BT.709).
    pub colour_primaries: u8,
    /// Transfer characteristics (ISO/IEC 23001-8; 1 = BT.709).
    pub transfer_characteristics: u8,
    /// Matrix coefficients (ISO/IEC 23001-8; 1 = BT.709).
    pub matrix_coefficients: u8,
}

impl VpConfig {
    /// VP9 defaults for a WebM profile/level pair: 8-bit samples,
    /// 4:2:0 chroma colocated with the luma (0,0) — the position the
    /// VP9 bitstream uses — limited range, and a BT.709 color
    /// description (1/1/1), the color a VP9 recording of a screen
    /// carries. Task 4.2 overrides any field the input track signals.
    #[must_use]
    pub fn vp9_defaults(profile: u8, level: u8) -> Self {
        Self {
            profile,
            level,
            bit_depth: 8,
            chroma_subsampling: 1,
            full_range: false,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
        }
    }

    /// VP8 defaults: profile 0 is the binding's requirement for
    /// VP8. The binding defines no VP8 levels and only requires the
    /// field to hold a value from the shared table; 31 (level 3.1)
    /// is written as that valid entry — demuxers do not gate VP8
    /// playback on it. The remaining fields mirror
    /// [`VpConfig::vp9_defaults`]: 8-bit colocated 4:2:0, limited
    /// range, BT.709.
    #[must_use]
    pub fn vp8_defaults() -> Self {
        Self {
            profile: 0,
            level: 31,
            bit_depth: 8,
            chroma_subsampling: 1,
            full_range: false,
            colour_primaries: 1,
            transfer_characteristics: 1,
            matrix_coefficients: 1,
        }
    }
}

/// The `vpcC` VP codec configuration box (VP Codec ISO Media File
/// Format Binding v1.1: `VPCodecConfigurationBox extends FullBox
/// ('vpcC', version = 1, 0)`). Version 1 is what the current binding
/// specifies (version 0 is deprecated); the record packs profile,
/// level, bitDepth(4)|chromaSubsampling(3)|videoFullRangeFlag(1),
/// then the three ISO/IEC 23001-8 color integers, then a 2-byte
/// `codecInitializationDataSize` that MUST be 0 for VP8 and VP9 —
/// a 12-byte payload, 20-byte box.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
// The fourcc casing IS the box's identity: 'vpcC'/'av1C'/'dOps'
// are the names the source specs use, kept verbatim so the
// writer reads against them.
#[allow(non_snake_case)]
pub fn vpcC_box(config: &VpConfig) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(12);
    payload.extend_from_slice(&[1, 0, 0, 0]); // version 1, flags 0
    payload.push(config.profile);
    payload.push(config.level);
    payload.push(
        ((config.bit_depth & 0x0F) << 4)
            | ((config.chroma_subsampling & 0x07) << 1)
            | u8::from(config.full_range),
    );
    payload.push(config.colour_primaries);
    payload.push(config.transfer_characteristics);
    payload.push(config.matrix_coefficients);
    push_u16(&mut payload, 0); // codecInitializationDataSize: MUST be 0 for VP8/VP9
    leaf(*b"vpcC", payload).map_err(|e| mux_error("writing the vpcC box", e))
}

/// The AV1 codec configuration an `av1C` box carries (AOM "AV1 Codec
/// ISO Media File Format Binding" v1.2.0 §2.3.4: every field SHALL
/// equal its Sequence Header OBU value). WebM hands the remux the
/// track's config OBUs as AV1 CodecPrivate — bare, or behind the
/// 4-byte `AV1CodecConfigurationRecord` real muxers write; task 4.2
/// fills the fixed fields from the parsed sequence header and passes
/// the OBU bytes as `config_obus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1Config {
    /// `seq_profile` from the sequence header (3 bits on the wire).
    pub seq_profile: u8,
    /// `seq_level_idx[0]` (5 bits on the wire).
    pub seq_level_idx_0: u8,
    /// `seq_tier[0]`.
    pub seq_tier_0: bool,
    /// `high_bitdepth` flag.
    pub high_bitdepth: bool,
    /// `twelve_bit` flag; 0 when the header omits it.
    pub twelve_bit: bool,
    /// `mono_chrome` flag.
    pub monochrome: bool,
    /// `subsampling_x`.
    pub chroma_subsampling_x: bool,
    /// `subsampling_y`.
    pub chroma_subsampling_y: bool,
    /// `chroma_sample_position` (2 bits on the wire).
    pub chroma_sample_position: u8,
    /// Whether `initial_presentation_delay_minus_one` is present.
    pub initial_presentation_delay_present: bool,
    /// Samples-minus-one to decode before presenting the first
    /// sample; 4 bits, ignored when the present flag is false.
    pub initial_presentation_delay_minus_one: u8,
    /// The sequence header OBU(s), carried verbatim (the binding's
    /// `configOBUs`).
    pub config_obus: Vec<u8>,
}

/// The `av1C` AV1 codec configuration box (AOM AV1 ISOBMFF binding
/// §2.3): a **plain box** — no full-box version/flags prefix —
/// holding marker(1)|version(7) (0x81), seq_profile(3)|
/// seq_level_idx_0(5), the packed tier/bit-depth/monochrome/
/// subsampling/position byte, the presentation-delay byte, then the
/// sequence-header config OBUs.
///
/// # Errors
///
/// [`ConviError::Mux`] if mp4-core refuses the payload.
// The fourcc casing IS the box's identity: 'vpcC'/'av1C'/'dOps'
// are the names the source specs use, kept verbatim so the
// writer reads against them.
#[allow(non_snake_case)]
pub fn av1C_box(config: &Av1Config) -> Result<Box_, ConviError> {
    let mut payload = Vec::with_capacity(4 + config.config_obus.len());
    payload.push(0x81); // marker(1) | version(7) — both fixed at 1
    payload.push(((config.seq_profile & 0x07) << 5) | (config.seq_level_idx_0 & 0x1F));
    payload.push(
        (u8::from(config.seq_tier_0) << 7)
            | (u8::from(config.high_bitdepth) << 6)
            | (u8::from(config.twelve_bit) << 5)
            | (u8::from(config.monochrome) << 4)
            | (u8::from(config.chroma_subsampling_x) << 3)
            | (u8::from(config.chroma_subsampling_y) << 2)
            | (config.chroma_sample_position & 0x03),
    );
    payload.push(
        (u8::from(config.initial_presentation_delay_present) << 4)
            | (config.initial_presentation_delay_minus_one & 0x0F),
    );
    payload.extend_from_slice(&config.config_obus);
    leaf(*b"av1C", payload).map_err(|e| mux_error("writing the av1C box", e))
}

// ===== audio codec configuration (Opus) ===============================

/// The OpusHead fields a `dOps` box carries (RFC 6716 §5.1.2, mapped
/// by opus-codec.org "Encapsulation of Opus in ISO Base Media File
/// Format" §4.3.2). WebM stores an entire OpusHead packet as the
/// track's CodecPrivate;
/// [`OpusHead::from_opus_head_packet`](Self::from_opus_head_packet)
/// maps it. The packet's version field is validated (RFC 6716: MUST
/// be 1) and *not* carried — the dOps box has its own Version field,
/// which that spec pins to 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusHead {
    /// The OutputChannelCount: how many PCM channels the decoder
    /// emits. The Opus sample entry repeats this in its channelcount
    /// field (the spec: identical to OutputChannelCount).
    pub channel_count: u8,
    /// Priming samples at 48 kHz to discard from decoder output
    /// (informative for whole-file playback; the edit list owns the
    /// actual trimming, which this crate's minimal files don't use).
    pub pre_skip: u16,
    /// The rate the stream was *created* at; Opus always decodes at
    /// 48 kHz regardless.
    pub input_sample_rate: u32,
    /// Output gain in 8.8 fixed point, applied by the decoder.
    pub output_gain: i16,
    /// 0 for mono/stereo (no mapping table), 1+ for multichannel.
    pub channel_mapping_family: u8,
    /// Stream count from the channel mapping table; meaningful only
    /// for nonzero families.
    pub stream_count: u8,
    /// Coupled-stream count; meaningful only for nonzero families.
    pub coupled_count: u8,
    /// The channel mapping table: one byte per output channel;
    /// empty for family 0.
    pub channel_mapping: Vec<u8>,
}

impl OpusHead {
    /// Map a WebM CodecPrivate OpusHead packet (RFC 6716 §5.1.2) into
    /// the fields `dOps` needs. The packet's fields are
    /// **little-endian** — the one little-endian input in this crate —
    /// while the dOps box stores them big-endian; the flip happens
    /// between the parse and the write.
    ///
    /// For family 0 the packet carries no mapping table, and the
    /// RFC's implicit mapping applies (one stream, coupled exactly
    /// when the output is stereo); the implied counts are stored so
    /// the struct is complete either way.
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] unless the packet is a real OpusHead: the
    /// 8-byte magic must match, the version must be 1 (RFC 6716
    /// §5.1.1: "The version number MUST always be 1"), and it must be
    /// long enough for the fixed fields plus the channel mapping
    /// table when the family is nonzero.
    pub fn from_opus_head_packet(packet: &[u8]) -> Result<Self, ConviError> {
        const MAGIC: &[u8; 8] = b"OpusHead";
        let byte = |index: usize| -> Result<u8, ConviError> {
            packet.get(index).copied().ok_or_else(|| {
                mux_invalid(format!(
                    "truncated OpusHead packet: no byte at index {index}"
                ))
            })
        };

        if !packet.starts_with(MAGIC) {
            return Err(mux_invalid(
                "the CodecPrivate is not an OpusHead packet (missing the \"OpusHead\" magic)"
                    .to_owned(),
            ));
        }
        let version = byte(8)?;
        if version != 1 {
            return Err(mux_invalid(format!(
                "unsupported OpusHead version {version}: RFC 6716 requires version 1"
            )));
        }
        let channel_count = byte(9)?;
        let pre_skip = u16::from_le_bytes([byte(10)?, byte(11)?]);
        let input_sample_rate = u32::from_le_bytes([byte(12)?, byte(13)?, byte(14)?, byte(15)?]);
        let output_gain = i16::from_le_bytes([byte(16)?, byte(17)?]);
        let channel_mapping_family = byte(18)?;

        if channel_mapping_family == 0 {
            // The RFC's implicit mapping: one stream, coupled when stereo.
            return Ok(Self {
                channel_count,
                pre_skip,
                input_sample_rate,
                output_gain,
                channel_mapping_family,
                stream_count: 1,
                coupled_count: u8::from(channel_count == 2),
                channel_mapping: Vec::new(),
            });
        }

        let stream_count = byte(19)?;
        let coupled_count = byte(20)?;
        let mut channel_mapping = Vec::with_capacity(usize::from(channel_count));
        for index in 0..usize::from(channel_count) {
            channel_mapping.push(byte(21 + index)?);
        }
        Ok(Self {
            channel_count,
            pre_skip,
            input_sample_rate,
            output_gain,
            channel_mapping_family,
            stream_count,
            coupled_count,
            channel_mapping,
        })
    }
}

/// The `dOps` Opus-specific box (opus-codec.org "Encapsulation of
/// Opus in ISO Base Media File Format" §4.3.2: `OpusSpecificBox
/// extends Box('dOps')` — a plain box, **not** a full box). The
/// fields mirror the RFC 6716 OpusHead fields in big-endian order,
/// starting with the box's own Version field, which the spec pins to
/// 0 (distinct from the OpusHead packet version of 1). A nonzero
/// mapping family appends the channel mapping table
/// (StreamCount, CoupledCount, one mapping byte per output channel).
///
/// # Errors
///
/// [`ConviError::Mux`] if a nonzero family's mapping table does not
/// have exactly `channel_count` entries, or if mp4-core refuses the
/// payload.
// The fourcc casing IS the box's identity: 'vpcC'/'av1C'/'dOps'
// are the names the source specs use, kept verbatim so the
// writer reads against them.
#[allow(non_snake_case)]
pub fn dOps_box(head: &OpusHead) -> Result<Box_, ConviError> {
    if head.channel_mapping_family != 0
        && head.channel_mapping.len() != usize::from(head.channel_count)
    {
        return Err(mux_invalid(format!(
            "channel mapping table has {} entries but the OpusHead declares {} channels",
            head.channel_mapping.len(),
            head.channel_count
        )));
    }
    let mut payload = Vec::with_capacity(11 + head.channel_mapping.len());
    payload.push(0); // Version: 0 (the dOps box version, not OpusHead's 1)
    payload.push(head.channel_count);
    push_u16(&mut payload, head.pre_skip);
    push_u32(&mut payload, head.input_sample_rate);
    // The gain's two's-complement bit pattern is the field's content.
    push_u16(&mut payload, head.output_gain as u16);
    payload.push(head.channel_mapping_family);
    if head.channel_mapping_family != 0 {
        payload.push(head.stream_count);
        payload.push(head.coupled_count);
        payload.extend_from_slice(&head.channel_mapping);
    }
    leaf(*b"dOps", payload).map_err(|e| mux_error("writing the dOps box", e))
}

// ===== sample entries ===============================================

/// The shared `VisualSampleEntry` payload prefix (ISO/IEC 14496-12
/// §12.1.3): 78 bytes ending at the `pre_defined` -1, with the
/// codec's configuration box appended after it. The width/height pair
/// is the stream's maximum frame size ("an upper bound of the video
/// in the container", per the VP binding); the resolution fields are
/// the spec's 72 dpi template and `depth` is 0x0018 (24-bit color).
fn visual_entry_payload(width: u16, height: u16, compressor: &str, config: &Box_) -> Vec<u8> {
    let mut payload = Vec::with_capacity(78);
    payload.extend_from_slice(&[0; 6]); // reserved
    push_u16(&mut payload, 1); // data_reference_index
    push_u16(&mut payload, 0); // pre_defined
    push_u16(&mut payload, 0); // reserved
    payload.extend_from_slice(&[0; 12]); // pre_defined[3]
    push_u16(&mut payload, width);
    push_u16(&mut payload, height);
    push_u32(&mut payload, 0x0048_0000); // horizresolution: 72 dpi
    push_u32(&mut payload, 0x0048_0000); // vertresolution: 72 dpi
    push_u32(&mut payload, 0); // reserved
    push_u16(&mut payload, 1); // frame_count
    // compressorname: a 32-byte field, the first byte the number of
    // displayable bytes that follow (the binding's RECOMMENDED
    // form), zero-padded.
    let mut name = [0u8; 32];
    let shown = compressor.len().min(31);
    name[0] = u8::try_from(shown).unwrap_or(0);
    name[1..1 + shown].copy_from_slice(&compressor.as_bytes()[..shown]);
    payload.extend_from_slice(&name);
    push_u16(&mut payload, 0x0018); // depth
    push_u16(&mut payload, 0xFFFF); // pre_defined: -1
    payload.extend_from_slice(&config.to_bytes());
    payload
}

/// The `vp09` sample entry (VP Codec ISO Media File Format Binding:
/// `VP9SampleEntry extends VisualSampleEntry('vp09')` with exactly
/// one `vpcC`). The compressorname is the binding's RECOMMENDED
/// "\012VPC Coding".
///
/// # Errors
///
/// [`ConviError::Mux`] if the `vpcC` cannot be built or mp4-core
/// refuses the payload.
pub fn vp09_sample_entry(width: u16, height: u16, config: &VpConfig) -> Result<Box_, ConviError> {
    let vpcc = vpcC_box(config)?;
    let payload = visual_entry_payload(width, height, "VPC Coding", &vpcc);
    leaf(*b"vp09", payload).map_err(|e| mux_error("writing the vp09 sample entry", e))
}

/// The `vp08` sample entry (VP Codec ISO Media File Format Binding:
/// `VP8SampleEntry extends VisualSampleEntry('vp08')` with exactly
/// one `vpcC`). The binding pins VP8 to profile 0, so a nonzero
/// profile is refused here rather than written into a non-conformant
/// file.
///
/// # Errors
///
/// [`ConviError::Mux`] if `config.profile` is not 0 (the binding:
/// "VP8 only supports a profile value of 0"), or for the same
/// reasons as [`vp09_sample_entry`].
pub fn vp08_sample_entry(width: u16, height: u16, config: &VpConfig) -> Result<Box_, ConviError> {
    if config.profile != 0 {
        return Err(mux_invalid(format!(
            "VP8 only supports vpcC profile 0 (VP Codec ISO Media File Format Binding), got {}",
            config.profile
        )));
    }
    let vpcc = vpcC_box(config)?;
    let payload = visual_entry_payload(width, height, "VPC Coding", &vpcc);
    leaf(*b"vp08", payload).map_err(|e| mux_error("writing the vp08 sample entry", e))
}

/// The `av01` sample entry (AOM AV1 ISOBMFF binding §2.2:
/// `AV1SampleEntry extends VisualSampleEntry('av01')` with exactly
/// one `av1C`). The compressorname is the binding's RECOMMENDED
/// "\012AOM Coding"; the width/height equal the sequence header's
/// max_frame_width_minus_1 + 1 / height pair (binding §2.2.4).
///
/// # Errors
///
/// [`ConviError::Mux`] if the `av1C` cannot be built or mp4-core
/// refuses the payload.
pub fn av01_sample_entry(width: u16, height: u16, config: &Av1Config) -> Result<Box_, ConviError> {
    let av1c = av1C_box(config)?;
    let payload = visual_entry_payload(width, height, "AOM Coding", &av1c);
    leaf(*b"av01", payload).map_err(|e| mux_error("writing the av01 sample entry", e))
}

/// The shared `AudioSampleEntry` payload (ISO/IEC 14496-12 §12.2.3):
/// 28 bytes, no child boxes at this layer (the codec's own box —
/// `dOps` for Opus — is appended by the entry builder).
///
/// The `samplerate` field is 16.16 fixed point, so it cannot carry a
/// rate above 65 535 Hz; the two entries this crate writes target
/// 48 kHz (Opus, by spec) and 44.1 kHz (`sowt`), and a higher value
/// saturates rather than wrapping into a nonsense rate.
fn audio_entry_payload(channel_count: u16, sample_rate: u32) -> Vec<u8> {
    let mut payload = Vec::with_capacity(28);
    payload.extend_from_slice(&[0; 6]); // reserved
    push_u16(&mut payload, 1); // data_reference_index
    payload.extend_from_slice(&[0; 8]); // reserved (2 × u32)
    push_u16(&mut payload, channel_count);
    push_u16(&mut payload, 16); // samplesize: 16-bit samples
    push_u16(&mut payload, 0); // pre_defined
    push_u16(&mut payload, 0); // reserved
    push_u32(&mut payload, sample_rate.min(65_535) << 16);
    payload
}

/// The `Opus` sample entry (opus-codec.org "Encapsulation of Opus in
/// ISO Base Media File Format" §4.3.1: `OpusSampleEntry extends
/// AudioSampleEntry('Opus')` with exactly one `dOps`). The spec pins
/// the three AudioSampleEntry fields: channelcount equals the dOps
/// OutputChannelCount, samplesize is 16, and samplerate is
/// 48000<<16 — the *output* rate, regardless of the input rate the
/// dOps carries, because Opus always decodes at 48 kHz.
///
/// # Errors
///
/// [`ConviError::Mux`] if the OpusHead declares zero channels, if
/// its mapping table is inconsistent (see [`dOps_box`]), or if
/// mp4-core refuses the payload.
pub fn opus_sample_entry(head: &OpusHead) -> Result<Box_, ConviError> {
    if head.channel_count == 0 {
        return Err(mux_invalid(
            "an Opus sample entry needs at least one channel".to_owned(),
        ));
    }
    let dops = dOps_box(head)?;
    let mut payload = audio_entry_payload(u16::from(head.channel_count), 48_000);
    payload.extend_from_slice(&dops.to_bytes());
    leaf(*b"Opus", payload).map_err(|e| mux_error("writing the Opus sample entry", e))
}

/// The `sowt` sample entry: QuickTime's 16-bit **little-endian** PCM
/// audio sample entry — a bare AudioSampleEntry with no child boxes.
/// This is the LPCM target design.md picks for Vorbis audio ("Opus
/// passthrough or Vorbis → LPCM"; technology stack: "Opus/LPCM"),
/// because a Vorbis decode yields uncompressed samples that `sowt`
/// stores exactly as they are.
///
/// # Errors
///
/// [`ConviError::Mux`] if `channels` is zero or `sample_rate` is zero
/// (neither yields a playable track), or if mp4-core refuses the
/// payload.
pub fn sowt_sample_entry(channels: u16, sample_rate: u32) -> Result<Box_, ConviError> {
    if channels == 0 {
        return Err(mux_invalid(
            "a sowt sample entry needs at least one channel".to_owned(),
        ));
    }
    if sample_rate == 0 {
        return Err(mux_invalid(
            "a sowt sample entry needs a positive sample rate".to_owned(),
        ));
    }
    let payload = audio_entry_payload(channels, sample_rate);
    leaf(*b"sowt", payload).map_err(|e| mux_error("writing the sowt sample entry", e))
}

#[cfg(test)]
mod tests {
    //! Behavioral tests for the box layer (task 4.1). Three layers of
    //! evidence, so correctness never rests on one reader:
    //!
    //! 1. **Exact-bytes** tests pinning each sample entry and config
    //!    box to its spec's wire form.
    //! 2. A **round-trip** test that parses a complete minimal
    //!    progressive MP4 back with *mp4-core's own reader*
    //!    (`Mp4File::parse`, `read_sample_table`,
    //!    `read_video_dimensions_in`) — the validation the task
    //!    prescribes while symphonia's `isomp4` feature is still
    //!    outside this task's boundary (task 6.2 adds it).
    //! 3. A **manual header walk** over the serialized bytes asserting
    //!    every box's declared size equals the bytes it spans, and
    //!    every container equals 8 + the sum of its children — the
    //!    size-recomputation guarantee stated independently of any
    //!    parser.

    use super::*;
    use mp4_core::container::parse_boxes;
    use mp4_core::moov::FileType;
    use mp4_core::moov::{HandlerType, MediaHeader, MovieHeader, TrackHeader};
    use mp4_core::moov::{Mp4File, read_video_dimensions_in};
    use mp4_core::sample::read_sample_table;

    // -- shared fixtures ------------------------------------------------

    /// A VP9 profile-0, level-3.0 (value 30) configuration: 8-bit,
    /// 4:2:0 chroma colocated with the luma (0,0) — the position VP9
    /// uses — limited range, and BT.709 color description (1/1/1 in
    /// ISO/IEC 23001-8), the color a VP9 WebM recording of a screen
    /// carries. The exact bytes this yields are pinned by
    /// `vp09_sample_entry_matches_the_spec_wire_form`.
    fn vp9_profile0_config() -> VpConfig {
        VpConfig::vp9_defaults(0, 30)
    }

    /// A typical WebM Opus track's OpusHead: stereo, 312 samples of
    /// pre-skip, created from 48 kHz input (the WebM Mappings write
    /// the *input* rate even for resampled streams; Opus always
    /// decodes at 48 kHz), unity gain, family-0 channel mapping.
    fn stereo_opus_head() -> OpusHead {
        OpusHead {
            channel_count: 2,
            pre_skip: 312,
            input_sample_rate: 48_000,
            output_gain: 0,
            channel_mapping_family: 0,
            stream_count: 1,
            coupled_count: 1,
            channel_mapping: Vec::new(),
        }
    }

    /// The RFC 6716 §5.1.2 OpusHead packet for [`stereo_opus_head`] as
    /// it appears inside a WebM track's CodecPrivate: magic "OpusHead"
    /// then **little-endian** version, channel count, pre-skip, input
    /// sample rate, output gain, and channel-mapping family.
    fn opus_head_packet() -> Vec<u8> {
        let mut packet = b"OpusHead".to_vec();
        packet.push(1); // version (RFC 6716: MUST be 1)
        packet.push(2); // output channel count
        packet.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
        packet.extend_from_slice(&48_000u32.to_le_bytes()); // input sample rate
        packet.extend_from_slice(&0i16.to_le_bytes()); // output gain (8.8 fixed)
        packet.push(0); // channel mapping family
        packet
    }

    /// The 16 bytes of `mdat` payload: 5 + 3 bytes of (dummy) VP9
    /// samples and 4 + 4 bytes of (dummy) Opus packets. Non-zero, so
    /// no parser mistakes it for trailing padding.
    fn mdat_payload() -> Vec<u8> {
        vec![0xA5; 16]
    }

    /// The minimal video track of the round-trip file: VP9 1280x720,
    /// timescale 90 kHz, two samples of 45 000 ticks (0.5 s each) in
    /// one chunk, the first a keyframe (`stss`).
    fn vp09_video_trak(chunk_offsets: &[u32]) -> Result<Box_, ConviError> {
        let stbl = stbl_box(vec![
            stsd_box(vec![vp09_sample_entry(1280, 720, &vp9_profile0_config())?])?,
            stts_box(&[(2, 45_000)])?,
            stss_box(&[1])?,
            stsc_box(&[(1, 2, 1)])?,
            stsz_box(&[5, 3])?,
            stco_box(chunk_offsets)?,
        ])?;
        let minf = minf_box(vmhd_box()?, stbl)?;
        let mdia = mdia_box(mdhd_box(90_000, 90_000)?, hdlr_box(*b"vide")?, minf)?;
        trak_box(
            tkhd_box(
                1,
                1000,
                TrackKind::Video {
                    width: 1280,
                    height: 720,
                },
            )?,
            mdia,
        )
    }

    /// The minimal audio track of the round-trip file: stereo Opus,
    /// timescale 48 kHz (the Opus-in-ISOBMFF requirement), two samples
    /// of 960 ticks (one 20 ms Opus frame each) in one chunk.
    fn opus_audio_trak(chunk_offsets: &[u32]) -> Result<Box_, ConviError> {
        let stbl = stbl_box(vec![
            stsd_box(vec![opus_sample_entry(&stereo_opus_head())?])?,
            stts_box(&[(2, 960)])?,
            stsc_box(&[(1, 2, 1)])?,
            stsz_box(&[4, 4])?,
            stco_box(chunk_offsets)?,
        ])?;
        let minf = minf_box(smhd_box()?, stbl)?;
        let mdia = mdia_box(mdhd_box(48_000, 1_920)?, hdlr_box(*b"soun")?, minf)?;
        trak_box(tkhd_box(2, 40, TrackKind::Audio)?, mdia)
    }

    /// A complete minimal progressive MP4: `ftyp` + `moov` (one VP9
    /// video `trak`, one Opus audio `trak`, with fully populated sample
    /// tables) + `mdat` — the file task 4.2 will grow out of real
    /// WebM packets.
    ///
    /// The `stco` chunk offsets point into `mdat`, so the file is
    /// built in two passes: one with zeroed offsets measures where
    /// `mdat`'s payload starts (offset entries are fixed-width, so
    /// the moov's size is identical in both passes), and the second
    /// writes the real offsets.
    fn minimal_file() -> Vec<u8> {
        let ftyp = ftyp_box(*b"isom", 512, &[*b"isom", *b"iso2", *b"mp42"]).expect("ftyp builds");
        let moov_probe = moov_box(
            mvhd_box(1000, 1000, 3).expect("mvhd builds"),
            vec![
                vp09_video_trak(&[0, 0]).expect("video trak builds"),
                opus_audio_trak(&[0, 0]).expect("audio trak builds"),
            ],
        )
        .expect("moov builds");

        let mdat_data_start =
            u32::try_from(ftyp.encoded_len() + moov_probe.encoded_len() + 8).expect("file fits");
        let video_offsets = [mdat_data_start, mdat_data_start + 5];
        let audio_offsets = [mdat_data_start + 8, mdat_data_start + 12];

        let moov = moov_box(
            mvhd_box(1000, 1000, 3).expect("mvhd builds"),
            vec![
                vp09_video_trak(&video_offsets).expect("video trak builds"),
                opus_audio_trak(&audio_offsets).expect("audio trak builds"),
            ],
        )
        .expect("moov builds");
        assert_eq!(
            moov.encoded_len(),
            moov_probe.encoded_len(),
            "filling the chunk offsets must not change any box size"
        );

        let mut file = ftyp.to_bytes();
        file.extend_from_slice(&moov.to_bytes());
        file.extend_from_slice(&mdat_box(mdat_payload()).expect("mdat builds").to_bytes());
        file
    }

    /// Walk a sequence of serialized boxes, asserting each one's
    /// declared size spans exactly its bytes, each container's size is
    /// 8 + the sum of its children, and the sequence tiles its
    /// container without gaps — the size-recomputation contract read
    /// straight off the wire, with no parser involved.
    ///
    /// `stsd` and `dref` are full boxes whose payloads start with a
    /// version/flags (+ entry count) prefix ahead of the child boxes;
    /// the sample entries inside `stsd` are leaves whose embedded
    /// config boxes are pinned by the exact-bytes tests instead.
    fn walk_boxes(buf: &[u8]) -> Vec<(BoxType, usize)> {
        let mut seen = Vec::new();
        let mut offset = 0;
        while offset < buf.len() {
            let header = &buf[offset..];
            assert!(header.len() >= 8, "truncated box header at byte {offset}");
            let size = usize::try_from(u32::from_be_bytes(
                header[..4].try_into().expect("size field"),
            ))
            .expect("box size fits the address space");
            let box_type: BoxType = header[4..8].try_into().expect("type field");
            assert!(
                size >= 8,
                "{box_type:?} size {size} below the 8-byte header"
            );
            assert!(
                offset + size <= buf.len(),
                "{box_type:?} declares {size} bytes but only {} remain",
                buf.len() - offset
            );
            let body = &buf[offset + 8..offset + size];
            match &box_type {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf" => {
                    walk_boxes(body);
                }
                b"stsd" | b"dref" => {
                    // Full-box containers: version+flags (and entry
                    // count) precede the child boxes.
                    assert!(body.len() >= 8, "{box_type:?} lacks its full-box prefix");
                    walk_boxes(&body[8..]);
                }
                b"mvhd" => assert_eq!(body.len(), 100, "mvhd version-0 payload"),
                b"tkhd" => assert_eq!(body.len(), 84, "tkhd version-0 payload"),
                b"mdhd" => assert_eq!(body.len(), 24, "mdhd version-0 payload"),
                b"hdlr" => assert_eq!(body.len(), 25, "hdlr payload with empty name"),
                b"vmhd" => assert_eq!(body.len(), 12, "vmhd payload"),
                b"smhd" => assert_eq!(body.len(), 8, "smhd payload"),
                _ => {}
            }
            seen.push((box_type, size));
            offset += size;
        }
        assert_eq!(offset, buf.len(), "boxes must tile their container exactly");
        seen
    }

    // -- top-level and header boxes ------------------------------------

    /// `ftyp` writes major + minor + compatible brands, and the brand
    /// list is what downstream tools read first (the Opus-in-ISOBMFF
    /// spec requires the `iso2` brand — roll groups — for any file
    /// with an Opus track).
    #[test]
    fn ftyp_box_round_trips_its_brands() {
        let ftyp = ftyp_box(*b"isom", 512, &[*b"isom", *b"iso2", *b"mp42"]).expect("ftyp builds");

        let bytes = ftyp.to_bytes();
        assert_eq!(bytes.len(), 28, "8-byte header + 8 fixed + 3 brands");
        let parsed = parse_boxes(&bytes).expect("ftyp parses");
        assert_eq!(parsed.len(), 1);
        let file_type = FileType::parse(&parsed[0].payload).expect("ftyp payload parses");
        assert_eq!(file_type.major_brand, *b"isom");
        assert_eq!(file_type.minor_version, 512);
        assert_eq!(
            file_type.compatible_brands,
            vec![*b"isom", *b"iso2", *b"mp42"]
        );
    }

    /// `mvhd` version 0: the fields mp4-core's `MovieHeader::parse`
    /// reads back are the ones every demuxer keys on — movie
    /// timescale, movie duration, 1.0 rate — plus the `next_track_ID`
    /// one larger than the highest track ID.
    #[test]
    fn mvhd_box_carries_movie_header_fields() {
        let mvhd = mvhd_box(1000, 1000, 3).expect("mvhd builds");

        assert_eq!(mvhd.payload.len(), 100, "mvhd version-0 payload size");
        let header = MovieHeader::parse(&mvhd.payload).expect("mvhd parses");
        assert_eq!(header.timescale, 1000);
        assert_eq!(header.duration_units, 1000);
        assert_eq!(header.duration_ms, 1000);
        assert_eq!(header.rate, 1.0);
        assert_eq!(
            &mvhd.payload[96..100],
            &[0, 0, 0, 3][..],
            "next_track_ID = 3"
        );
    }

    /// `tkhd` version 0 with flags enabled|in_movie: track ID and
    /// duration land where `TrackHeader::parse` reads them, video
    /// tracks carry their presentation size as 16.16 fixed point, and
    /// audio tracks carry the template 0x0100 volume instead.
    #[test]
    fn tkhd_box_carries_track_header_fields() {
        let video = tkhd_box(
            1,
            1000,
            TrackKind::Video {
                width: 1280,
                height: 720,
            },
        )
        .expect("video tkhd builds");
        assert_eq!(video.payload.len(), 84, "tkhd version-0 payload size");
        let header = TrackHeader::parse(&video.payload, 1000).expect("tkhd parses");
        assert_eq!(header.track_id, 1);
        assert_eq!(header.duration_movie_timescale, 1000);
        assert_eq!(header.duration_ms, 1000);
        assert!(header.enabled, "track_enabled flag");
        assert!(header.in_movie, "track_in_movie flag");
        assert_eq!(
            &video.payload[76..80],
            &[0x05, 0, 0, 0][..],
            "width 1280 as 16.16"
        );
        assert_eq!(
            &video.payload[80..84],
            &[0x02, 0xD0, 0, 0][..],
            "height 720 as 16.16"
        );

        let audio = tkhd_box(2, 40, TrackKind::Audio).expect("audio tkhd builds");
        assert_eq!(
            &audio.payload[36..38],
            &[0x01, 0x00][..],
            "audio volume = 0x0100"
        );
        assert_eq!(
            &audio.payload[76..84],
            &[0; 8][..],
            "audio has no presentation size"
        );
    }

    /// The `elst` Edit List Box, version 0: the Opus-in-ISOBMFF
    /// pre-skip trim's carrier — one entry whose `media_time` is the
    /// (positive) pre-skip and whose `segment_duration` is the
    /// trimmed presentation duration in the movie timescale, with
    /// the media rate fixed at 1.0. The wire form is fully
    /// determined: full-box version 0, entry count, then per entry
    /// u32 + i32 + 16.16 rate (ISO/IEC 14496-12 §8.6.6).
    #[test]
    fn elst_box_matches_the_iso_wire_form() {
        let elst = elst_box(&[Edit {
            segment_duration: 33_600,
            media_time: 312,
        }])
        .expect("elst builds");

        assert_eq!(
            elst.to_bytes(),
            vec![
                0, 0, 0, 28, b'e', b'l', b's', b't', // box header
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 1, // entry_count = 1
                0, 0, 0x83, 0x40, // segment_duration = 33_600 (movie timescale)
                0, 0, 0x01, 0x38, // media_time = 312 (media timescale): skip the pre-skip
                0, 1, 0, 0, // media_rate = 1.0 as 16.16
            ]
        );

        // Two entries double the entry count and repeat the
        // per-entry fields; a negative media_time is the
        // two's-complement i32 the field carries.
        let two = elst_box(&[
            Edit {
                segment_duration: 10,
                media_time: 0,
            },
            Edit {
                segment_duration: 20,
                media_time: -312,
            },
        ])
        .expect("elst builds");
        assert_eq!(&two.payload[4..8], &[0, 0, 0, 2][..], "entry_count = 2");
        assert_eq!(
            &two.payload[24..28],
            &[0xFF, 0xFF, 0xFE, 0xC8][..],
            "media_time -312 as i32"
        );
    }

    /// The `edts` container wraps its `elst`, and a `trak` carries the
    /// edit box between its `tkhd` and its `mdia` — the assembly the
    /// Opus-in-ISOBMFF edit-list requirement needs. The walk asserts
    /// the sizes recompute at every level (the same guarantee the
    /// round-trip file's walk pins).
    #[test]
    fn edts_and_trak_with_edits_assemble_in_spec_order() {
        let tkhd = tkhd_box(2, 40, TrackKind::Audio).expect("tkhd builds");
        let mdhd = mdhd_box(48_000, 1_920).expect("mdhd builds");
        let hdlr = hdlr_box(*b"soun").expect("hdlr builds");
        let stbl = stbl_box(vec![
            stsd_box(vec![sowt_sample_entry(2, 48_000).expect("entry")]).expect("stsd"),
        ])
        .expect("stbl");
        let minf = minf_box(smhd_box().expect("smhd"), stbl).expect("minf");
        let mdia = mdia_box(mdhd, hdlr, minf).expect("mdia");
        let elst = elst_box(&[Edit {
            segment_duration: 1608,
            media_time: 312,
        }])
        .expect("elst builds");

        let edts = edts_box(elst).expect("edts builds");
        let trak = trak_box_with_edits(tkhd, edts, mdia).expect("trak builds");

        let bytes = trak.to_bytes();
        let children = walk_boxes(&bytes[8..]);
        assert_eq!(
            children[0].0, *b"tkhd",
            "tkhd comes first, before the edit box"
        );
        assert_eq!(children[1].0, *b"edts", "edts between tkhd and mdia");
        assert_eq!(children[2].0, *b"mdia", "mdia last");
        // edts = 8-byte header + the 28-byte elst it wraps.
        assert_eq!(children[1].1, 36, "edts wraps its elst");
    }

    /// `mdhd` version 0: media timescale and duration in that
    /// timescale — for the audio track this is the 48 kHz the
    /// Opus-in-ISOBMFF spec mandates.
    #[test]
    fn mdhd_box_carries_media_timescale_and_duration() {
        let mdhd = mdhd_box(48_000, 1_920).expect("mdhd builds");

        let header = MediaHeader::parse(&mdhd.payload).expect("mdhd parses");
        assert_eq!(header.timescale, 48_000);
        assert_eq!(header.duration_units, 1_920);
        assert_eq!(header.duration_ms, 40);
    }

    /// `hdlr` puts the handler type at payload offset 8, where
    /// mp4-core's `Track::parse` (and every other demuxer) reads it.
    #[test]
    fn hdlr_box_declares_its_handler_type() {
        for (handler, kind) in [
            (*b"vide", HandlerType::Video),
            (*b"soun", HandlerType::Audio),
        ] {
            let hdlr = hdlr_box(handler).expect("hdlr builds");
            assert_eq!(
                &hdlr.payload[8..12],
                &handler[..],
                "handler_type at offset 8"
            );
            assert_eq!(
                mp4_core::moov::HandlerType::from_bytes(
                    hdlr.payload[8..12].try_into().expect("handler bytes")
                ),
                kind
            );
        }
    }

    /// The media-information boxes have fully determined wire forms:
    /// `vmhd` (full box, flags 1, zeroed graphicsmode/opcolor), `smhd`
    /// (full box, zeroed balance), and `dinf` wrapping a one-entry
    /// `dref` whose single `url ` entry is the self-contained flag
    /// form (no external data — everything lives in this file's
    /// `mdat`).
    #[test]
    fn media_header_and_data_information_boxes_have_the_spec_wire_form() {
        assert_eq!(
            vmhd_box().expect("vmhd builds").to_bytes(),
            [
                0, 0, 0, 20, b'v', b'm', b'h', b'd', // box header
                0, 0, 0, 1, // version 0, flags 1
                0, 0, // graphicsmode = copy
                0, 0, 0, 0, 0, 0, // opcolor[3]
            ]
        );

        assert_eq!(
            smhd_box().expect("smhd builds").to_bytes(),
            [
                0, 0, 0, 16, b's', b'm', b'h', b'd', // box header
                0, 0, 0, 0, // version 0, flags 0
                0, 0, // balance = 0
                0, 0, // reserved
            ]
        );

        assert_eq!(
            dinf_box().expect("dinf builds").to_bytes(),
            [
                0, 0, 0, 36, b'd', b'i', b'n', b'f', // dinf
                0, 0, 0, 28, b'd', b'r', b'e', b'f', // dref
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 1, // entry_count = 1
                0, 0, 0, 12, b'u', b'r', b'l', b' ', // url
                0, 0, 0, 1, // version 0, flags 1: data in this file
            ]
        );
    }

    // -- sample table boxes ---------------------------------------------

    /// The sample-table boxes have fully determined wire forms
    /// (ISO/IEC 14496-12 §8.5): full box headers, entry counts, and
    /// per-entry fixed fields, all big-endian.
    #[test]
    fn sample_table_boxes_have_the_iso_wire_form() {
        assert_eq!(
            stts_box(&[(2, 30_000)]).expect("stts builds").to_bytes(),
            [
                0, 0, 0, 24, b's', b't', b't', b's', //
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 1, // entry_count = 1
                0, 0, 0, 2, // sample_count = 2
                0, 0, 117, 48, // sample_delta = 30_000
            ]
        );

        assert_eq!(
            stss_box(&[1]).expect("stss builds").to_bytes(),
            [
                0, 0, 0, 20, b's', b't', b's', b's', //
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 1, // entry_count = 1
                0, 0, 0, 1, // sample 1 is a sync sample (1-based)
            ]
        );

        assert_eq!(
            stsc_box(&[(1, 2, 1)]).expect("stsc builds").to_bytes(),
            [
                0, 0, 0, 28, b's', b't', b's', b'c', //
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 1, // entry_count = 1
                0, 0, 0, 1, // first_chunk = 1 (1-based)
                0, 0, 0, 2, // samples_per_chunk = 2
                0, 0, 0, 1, // sample_description_index = 1
            ]
        );

        assert_eq!(
            stsz_box(&[5, 3]).expect("stsz builds").to_bytes(),
            [
                0, 0, 0, 28, b's', b't', b's', b'z', //
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 0, // sample_size = 0: per-sample sizes follow
                0, 0, 0, 2, // sample_count = 2
                0, 0, 0, 5, 0, 0, 0, 3, // the two sizes
            ]
        );

        assert_eq!(
            stco_box(&[8, 16]).expect("stco builds").to_bytes(),
            [
                0, 0, 0, 24, b's', b't', b'c', b'o', //
                0, 0, 0, 0, // version 0, flags 0
                0, 0, 0, 2, // entry_count = 2
                0, 0, 0, 8, 0, 0, 0, 16, // the two chunk offsets
            ]
        );
    }

    /// `stsd` is the one full-box container mp4-core's
    /// `full_box_container_box` helper cannot build correctly (it
    /// zero-fills the prefix, so the entry count would read 0); this
    /// layer writes the real count, which is what lets demuxers find
    /// the sample entries at all.
    #[test]
    fn stsd_box_declares_its_entry_count() {
        let entry = vp09_sample_entry(1280, 720, &vp9_profile0_config()).expect("entry builds");
        let stsd = stsd_box(vec![entry]).expect("stsd builds");

        assert_eq!(&stsd.payload[4..8], &[0, 0, 0, 1][..], "entry_count = 1");
        assert_eq!(
            stsd.to_bytes().len(),
            8 + 8 + 106,
            "header + prefix + vp09 entry"
        );
        let parsed = parse_boxes(&stsd.to_bytes()).expect("stsd parses");
        let stsd = &parsed[0];
        assert_eq!(
            stsd.children.len(),
            1,
            "mp4-core descends past the full-box prefix"
        );
        assert_eq!(stsd.children[0].box_type, *b"vp09");
        assert_eq!(
            stsd.children[0].payload.len(),
            98,
            "78 visual fields + 20 vpcC"
        );
    }

    // -- sample entries and codec configuration boxes ------------------

    /// The VP9 sample entry is a `VisualSampleEntry('vp09')` carrying
    /// exactly one `vpcC`, byte-for-byte as the VP Codec ISO Media
    /// File Format Binding v1.1 writes it: 78 bytes of visual fields
    /// then the 20-byte full box, version 1, with the 6-byte record
    /// and the 2-byte codec initialization data size (MUST be 0 for
    /// VP8/VP9). The compressorname is the spec's RECOMMENDED
    /// "\012VPC Coding" (10 + "VPC Coding" padded to 32 bytes).
    #[test]
    fn vp09_sample_entry_matches_the_spec_wire_form() {
        let entry = vp09_sample_entry(1280, 720, &vp9_profile0_config()).expect("entry builds");

        let mut expected = vec![
            0, 0, 0, 106, // box size: 8 + 78 + 20
            b'v', b'p', b'0', b'9', //
            0, 0, 0, 0, 0, 0, // reserved
            0, 1, // data_reference_index = 1
            0, 0, // pre_defined
            0, 0, // reserved
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // pre_defined[3]
            0x05, 0x00, // width = 1280
            0x02, 0xD0, // height = 720
            0x00, 0x48, 0x00, 0x00, // horizresolution = 72 dpi
            0x00, 0x48, 0x00, 0x00, // vertresolution = 72 dpi
            0, 0, 0, 0, // reserved
            0, 1, // frame_count = 1
        ];
        // compressorname: "\012VPC Coding" then zero padding to 32.
        let mut name = [0u8; 32];
        name[0] = 10;
        name[1..11].copy_from_slice(b"VPC Coding");
        expected.extend_from_slice(&name);
        expected.extend_from_slice(&[
            0x00, 0x18, // depth = 0x0018
            0xFF, 0xFF, // pre_defined = -1
            // vpcC: full box, version 1, flags 0
            0, 0, 0, 20, b'v', b'p', b'c', b'C', //
            1, 0, 0, 0,    // version 1, flags 0
            0,    // profile = 0
            30,   // level = 30 (Level 3.0)
            0x82, // bitDepth 8 | chromaSubsampling 1 | fullRange 0
            1,    // colourPrimaries = BT.709
            1,    // transferCharacteristics = BT.709
            1,    // matrixCoefficients = BT.709
            0, 0, // codecInitializationDataSize = 0 (MUST be 0 for VP9)
        ]);
        assert_eq!(entry.to_bytes(), expected);
    }

    /// The VP8 sample entry is the same VisualSampleEntry shape with
    /// the 'vp08' coding name; the binding constrains VP8 to profile
    /// 0 ("Note: VP8 only supports a profile value of 0"), which
    /// this layer enforces rather than writing a non-conformant file.
    #[test]
    fn vp08_sample_entry_uses_vpcc_and_rejects_nonzero_profile() {
        let config = VpConfig::vp8_defaults();
        let entry = vp08_sample_entry(640, 480, &config).expect("entry builds");
        let bytes = entry.to_bytes();
        assert_eq!(&bytes[4..8], b"vp08");
        // The vpcC sits at the fixed offset after the visual fields.
        let vpcc = parse_boxes(&bytes[8 + 78..]).expect("embedded vpcC parses");
        assert_eq!(vpcc.len(), 1);
        assert_eq!(vpcc[0].box_type, *b"vpcC");
        assert_eq!(vpcc[0].payload[4], 0, "VP8 profile must be 0");

        let bad = VpConfig {
            profile: 1,
            ..VpConfig::vp8_defaults()
        };
        assert!(
            matches!(
                vp08_sample_entry(640, 480, &bad),
                Err(ConviError::Mux { .. })
            ),
            "a non-zero VP8 profile must be refused as a Mux failure"
        );
    }

    /// The AV1 sample entry is `VisualSampleEntry('av01')` plus the
    /// `av1C` codec configuration box: the marker|version byte 0x81,
    /// the packed profile/level byte, the packed color byte, the
    /// presentation-delay byte, then the sequence-header config OBUs —
    /// a plain box, *not* a full box (AV1 ISOBMFF binding §2.3).
    #[test]
    fn av01_sample_entry_matches_the_spec_wire_form() {
        let config = Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 0,
            seq_tier_0: false,
            high_bitdepth: false,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: false,
            chroma_subsampling_y: false,
            chroma_sample_position: 0,
            initial_presentation_delay_present: false,
            initial_presentation_delay_minus_one: 0,
            config_obus: vec![0x0A, 0x0B, 0x01, 0x00, 0x09, 0x00, 0x00, 0x00],
        };
        let entry = av01_sample_entry(3840, 2160, &config).expect("entry builds");

        let mut expected = vec![
            0, 0, 0, 106, // box size: 8 + 78 + 8 + 4 + 8 OBUs
            b'a', b'v', b'0', b'1', //
            0, 0, 0, 0, 0, 0, // reserved
            0, 1, // data_reference_index = 1
            0, 0, // pre_defined
            0, 0, // reserved
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // pre_defined[3]
            0x0F, 0x00, // width = 3840
            0x08, 0x70, // height = 2160
            0x00, 0x48, 0x00, 0x00, //
            0x00, 0x48, 0x00, 0x00, //
            0, 0, 0, 0, //
            0, 1, //
        ];
        // compressorname: "\012AOM Coding" then zero padding to 32.
        let mut name = [0u8; 32];
        name[0] = 10;
        name[1..11].copy_from_slice(b"AOM Coding");
        expected.extend_from_slice(&name);
        expected.extend_from_slice(&[
            0x00, 0x18, // depth
            0xFF, 0xFF, // pre_defined = -1
            // av1C: plain box
            0, 0, 0, 20, b'a', b'v', b'1', b'C', //
            0x81, // marker(1) | version(1)
            0x00, // seq_profile 0 | seq_level_idx_0 0
            0x00, // tier/bitdepth/mono/subsampling/position all zero
            0x00, // no initial_presentation_delay
            0x0A, 0x0B, 0x01, 0x00, 0x09, 0x00, 0x00, 0x00, // configOBUs
        ]);
        assert_eq!(entry.to_bytes(), expected);
    }

    /// The Opus sample entry is `AudioSampleEntry('Opus')` with the
    /// three fields the Opus-in-ISOBMFF spec pins (channel count,
    /// samplesize 16, samplerate 48000<<16) followed by exactly one
    /// `dOps` carrying the RFC 6716 OpusHead fields big-endian.
    #[test]
    fn opus_sample_entry_matches_the_spec_wire_form() {
        let entry = opus_sample_entry(&stereo_opus_head()).expect("entry builds");

        assert_eq!(
            entry.to_bytes(),
            vec![
                0, 0, 0, 55, // box size: 8 + 28 + 19
                b'O', b'p', b'u', b's', //
                0, 0, 0, 0, 0, 0, // reserved
                0, 1, // data_reference_index = 1
                0, 0, 0, 0, 0, 0, 0, 0, // reserved[2]
                0, 2, // channelcount = 2
                0, 16, // samplesize = 16 (spec: SHALL be 16)
                0, 0, // pre_defined
                0, 0, // reserved
                0xBB, 0x80, 0x00, 0x00, // samplerate = 48000<<16 (spec: SHALL)
                // dOps: plain box, NOT a full box
                0, 0, 0, 19, b'd', b'O', b'p', b's', //
                0,    // Version = 0 (the box version; distinct from OpusHead's 1)
                2,    // OutputChannelCount
                0x01, 0x38, // PreSkip = 312
                0x00, 0x00, 0xBB, 0x80, // InputSampleRate = 48_000
                0x00, 0x00, // OutputGain = 0 (8.8 fixed)
                0,    // ChannelMappingFamily = 0
            ]
        );
    }

    /// WebM hands the muxer a WebM track's Opus identification packet:
    /// an RFC 6716 OpusHead with **little-endian** fields. `dOps`
    /// stores the same values **big-endian** (opus_in_isobmff §4.3.2:
    /// "all the data are stored as big-endian format"), so the
    /// mapping is the one place endianness flips in this crate.
    #[test]
    fn opus_head_packet_maps_little_endian_fields_to_dops() {
        let head = OpusHead::from_opus_head_packet(&opus_head_packet()).expect("OpusHead parses");
        assert_eq!(head.channel_count, 2);
        assert_eq!(head.pre_skip, 312);
        assert_eq!(head.input_sample_rate, 48_000);
        assert_eq!(head.output_gain, 0);
        assert_eq!(head.channel_mapping_family, 0);

        let dops = dOps_box(&head).expect("dOps builds");
        assert_eq!(
            dops.to_bytes(),
            vec![
                0, 0, 0, 19, b'd', b'O', b'p', b's', //
                0, 2, 0x01, 0x38, 0x00, 0x00, 0xBB, 0x80, 0x00, 0x00, 0,
            ]
        );
    }

    /// A family-N (N > 0) OpusHead carries a channel mapping table,
    /// and `dOps` carries it too (StreamCount, CoupledCount, then one
    /// mapping byte per output channel) — opus_in_isobmff §4.3.2.
    #[test]
    fn dops_carries_the_channel_mapping_table_for_nonzero_families() {
        let mut packet = opus_head_packet();
        packet[18] = 1; // channel mapping family 1
        packet.push(1); // stream count
        packet.push(1); // coupled count
        packet.extend_from_slice(&[0, 1]); // channel mapping: [0, 1]

        let head = OpusHead::from_opus_head_packet(&packet).expect("family-1 OpusHead parses");
        assert_eq!(head.channel_mapping, vec![0, 1]);

        let dops = dOps_box(&head).expect("dOps builds");
        assert_eq!(
            dops.payload,
            vec![
                0, 2, 0x01, 0x38, 0x00, 0x00, 0xBB, 0x80, 0x00, 0x00, // shared fields
                1,    // ChannelMappingFamily = 1
                1,    // StreamCount
                1,    // CoupledCount
                0, 1, // ChannelMapping
            ]
        );
    }

    /// Only an actual OpusHead passes the mapping: the RFC 6716 magic
    /// and version are normative MUSTs, and a short packet cannot
    /// hold the fields — both fail as `ConviError::Mux`.
    #[test]
    fn opus_head_parser_rejects_packets_that_are_not_opus_heads() {
        let mut wrong_magic = opus_head_packet();
        wrong_magic[3] = b'X';
        for bad in [
            wrong_magic,
            b"OpusHead\x01\x02\x01\x38\x00\x00\xBB\x80\x00".to_vec(), // 18 bytes: too short
        ] {
            assert!(
                matches!(
                    OpusHead::from_opus_head_packet(&bad),
                    Err(ConviError::Mux { .. })
                ),
                "a malformed OpusHead must fail as a Mux error: {:?}",
                bad
            );
        }

        let mut wrong_version = opus_head_packet();
        wrong_version[8] = 2;
        assert!(
            matches!(
                OpusHead::from_opus_head_packet(&wrong_version),
                Err(ConviError::Mux { .. })
            ),
            "RFC 6716: the OpusHead version MUST be 1"
        );
    }

    /// The `sowt` sample entry — QuickTime's 16-bit little-endian PCM —
    /// is a bare AudioSampleEntry: 28 bytes, no child boxes, with the
    /// channel count and the 16.16 sample rate design.md's LPCM path
    /// needs (Vorbis decodes to PCM; design.md: "Opus passthrough or
    /// Vorbis → LPCM").
    #[test]
    fn sowt_sample_entry_matches_the_quicktime_wire_form() {
        let entry = sowt_sample_entry(2, 44_100).expect("entry builds");

        assert_eq!(
            entry.to_bytes(),
            vec![
                0, 0, 0, 36, // box size: 8 + 28
                b's', b'o', b'w', b't', //
                0, 0, 0, 0, 0, 0, // reserved
                0, 1, // data_reference_index = 1
                0, 0, 0, 0, 0, 0, 0, 0, // reserved[2]
                0, 2, // channelcount = 2
                0, 16, // samplesize = 16 (little-endian samples)
                0, 0, // pre_defined
                0, 0, // reserved
                0xAC, 0x44, 0x00, 0x00, // samplerate = 44_100 << 16
            ]
        );
    }

    // -- the round trip: serialize, then parse back --------------------

    /// The observable completion of task 4.1, in this task's
    /// validation form: a minimal but complete progressive MP4
    /// (ftyp + moov[vp09 video trak, Opus audio trak] + mdat)
    /// serialized by this layer parses back through **mp4-core's
    /// reader** with both tracks intact — movie and media headers,
    /// the video dimensions, the sample tables, the sample entries,
    /// and the embedded `vpcC`/`dOps` config boxes. (Symphonia's
    /// MP4 demuxer takes over this role in task 6.2, whose boundary
    /// adds its `isomp4` feature.)
    #[test]
    fn minimal_progressive_file_round_trips_through_mp4_core() {
        let file = minimal_file();
        let payload = mdat_payload();

        let parsed = Mp4File::parse(&file).expect("mp4-core must parse the serialized file");

        // ftyp: major brand isom, and the iso2 brand the Opus spec requires.
        let file_type = parsed.file_type.expect("ftyp parsed");
        assert_eq!(file_type.major_brand, *b"isom");
        let iso2: BoxType = *b"iso2";
        assert!(
            file_type.compatible_brands.contains(&iso2),
            "Opus-in-ISOBMFF requires the iso2 compatible brand"
        );

        // mvhd: movie timescale 1000, duration 1000 ms.
        let movie = parsed.movie.expect("mvhd parsed");
        assert_eq!(movie.timescale, 1000);
        assert_eq!(movie.duration_ms, 1000);

        // Two tracks: video then audio, in moov order.
        assert_eq!(parsed.tracks.len(), 2, "one video track + one audio track");
        let video = &parsed.tracks[0];
        assert_eq!(video.handler, HandlerType::Video);
        assert_eq!(video.header.track_id, 1);
        assert!(video.header.enabled && video.header.in_movie);
        assert_eq!(video.header.duration_ms, 1000);
        assert_eq!(video.media.timescale, 90_000);
        assert_eq!(video.media.duration_ms, 1000);
        let audio = &parsed.tracks[1];
        assert_eq!(audio.handler, HandlerType::Audio);
        assert_eq!(audio.header.track_id, 2);
        assert_eq!(
            audio.media.timescale, 48_000,
            "the Opus track timescale (48 kHz)"
        );
        assert_eq!(audio.media.duration_ms, 40);

        // The top-level structure: ftyp, moov, mdat — and the mdat
        // payload is byte-identical to what was handed over.
        let top = parse_boxes(&file).expect("top-level boxes parse");
        let types: Vec<BoxType> = top.iter().map(|b| b.box_type).collect();
        assert_eq!(types, vec![*b"ftyp", *b"moov", *b"mdat"]);
        let mdat = &top[2];
        assert_eq!(mdat.payload, payload);

        // Video: dimensions from the sample entry, sample table from stbl.
        let moov = &top[1];
        assert_eq!(
            read_video_dimensions_in(moov),
            Some((1280, 720)),
            "width/height read from the vp09 sample entry"
        );
        let video_stbl = moov
            .children_of(*b"trak")
            .first()
            .expect("video trak")
            .child(*b"mdia")
            .expect("mdia")
            .child(*b"minf")
            .expect("minf")
            .child(*b"stbl")
            .expect("stbl");
        let video_table = read_sample_table(video_stbl).expect("video sample table reads");
        assert!(video_table.is_complete(), "every video sample is placed");
        assert_eq!(video_table.sample_count, 2);
        assert_eq!(video_table.durations, vec![45_000, 45_000]);
        assert_eq!(video_table.sizes, vec![5, 3]);
        assert_eq!(video_table.offsets.len(), 2);
        assert_eq!(
            video_table.sample_bytes(0, &file),
            Some(&payload[0..5]),
            "the stco offsets resolve sample 0 inside mdat"
        );

        // The vp09 sample entry: identity via mp4-core, config via a
        // sub-parse at the fixed offset after the visual fields.
        let video_stsd = video_stbl.child(*b"stsd").expect("stsd");
        assert_eq!(video_stsd.children.len(), 1);
        let video_entry = &video_stsd.children[0];
        assert_eq!(video_entry.box_type, *b"vp09");
        let vpcc = parse_boxes(&video_entry.payload[78..]).expect("embedded vpcC parses");
        assert_eq!(vpcc.len(), 1);
        assert_eq!(vpcc[0].box_type, *b"vpcC");
        assert_eq!(
            vpcc[0].payload,
            vec![1, 0, 0, 0, 0, 30, 0x82, 1, 1, 1, 0, 0],
            "version 1, profile 0, level 30, 8-bit colocated 4:2:0, BT.709, no init data"
        );

        // Audio: the Opus sample table and its dOps config box.
        let audio_stbl = moov
            .children_of(*b"trak")
            .get(1)
            .expect("audio trak")
            .child(*b"mdia")
            .expect("mdia")
            .child(*b"minf")
            .expect("minf")
            .child(*b"stbl")
            .expect("stbl");
        let audio_table = read_sample_table(audio_stbl).expect("audio sample table reads");
        assert!(audio_table.is_complete());
        assert_eq!(audio_table.sample_count, 2);
        assert_eq!(audio_table.durations, vec![960, 960], "20 ms Opus frames");
        assert_eq!(audio_table.sizes, vec![4, 4]);
        assert_eq!(
            audio_table.sample_bytes(1, &file),
            Some(&payload[12..16]),
            "the stco offsets resolve audio sample 1 inside mdat"
        );

        let audio_stsd = audio_stbl.child(*b"stsd").expect("stsd");
        assert_eq!(audio_stsd.children.len(), 1);
        let audio_entry = &audio_stsd.children[0];
        assert_eq!(audio_entry.box_type, *b"Opus");
        let dops = parse_boxes(&audio_entry.payload[28..]).expect("embedded dOps parses");
        assert_eq!(dops.len(), 1);
        assert_eq!(dops[0].box_type, *b"dOps");
        assert_eq!(
            dops[0].payload,
            vec![0, 2, 0x01, 0x38, 0x00, 0x00, 0xBB, 0x80, 0x00, 0x00, 0],
            "OpusHead fields, big-endian, mapping family 0"
        );
    }

    /// design.md, Testing Strategy (Unit Tests) — "MP4 box
    /// serialization: `boxes.rs` writes well-formed ftyp/moov/mdat
    /// for each supported sample entry (vp08/vp09/av01/opus/sowt)".
    ///
    /// Four of the five entries are pinned inside a complete file
    /// some reader parses back: `vp09` and `Opus` by
    /// [`minimal_progressive_file_round_trips_through_mp4_core`]
    /// here, `vp08` and `sowt` by the task 4.2 remux tests over the
    /// `vorbis+vp8` fixture. The fifth — `av01` — is byte-pinned as
    /// a standalone entry by
    /// [`av01_sample_entry_matches_the_spec_wire_form`] but had never
    /// been placed inside a file, and no committed fixture carries
    /// AV1, so no other suite would ever cover it (task 6.2's
    /// symphonia round trip included). This test closes that gap: a
    /// minimal video-only file whose one track is an `av01` sample
    /// entry serializes through the same public builders as
    /// [`minimal_file`], tiles exactly under the size walk, and
    /// parses back through mp4-core's reader — which whitelists the
    /// `av01` entry as video in its own dimension reader — with the
    /// AV1 dimensions, the complete sample table, and the embedded
    /// `av1C` intact.
    #[test]
    fn av01_video_file_round_trips_through_mp4_core() {
        /// The AV1 track of the file under test: one `av01` sample
        /// entry plus a two-sample table, in the same shape
        /// [`vp09_video_trak`] builds for the vp09 round trip.
        fn av01_trak(chunk_offsets: &[u32]) -> Result<Box_, ConviError> {
            let config = Av1Config {
                seq_profile: 0,
                seq_level_idx_0: 0,
                seq_tier_0: false,
                high_bitdepth: false,
                twelve_bit: false,
                monochrome: false,
                chroma_subsampling_x: false,
                chroma_subsampling_y: false,
                chroma_sample_position: 0,
                initial_presentation_delay_present: false,
                initial_presentation_delay_minus_one: 0,
                config_obus: vec![0x0A, 0x0B, 0x01, 0x00, 0x09, 0x00, 0x00, 0x00],
            };
            let stbl = stbl_box(vec![
                stsd_box(vec![av01_sample_entry(320, 240, &config)?])?,
                stts_box(&[(2, 45_000)])?,
                stss_box(&[1])?,
                stsc_box(&[(1, 2, 1)])?,
                stsz_box(&[5, 3])?,
                stco_box(chunk_offsets)?,
            ])?;
            let minf = minf_box(vmhd_box()?, stbl)?;
            let mdia = mdia_box(mdhd_box(90_000, 90_000)?, hdlr_box(*b"vide")?, minf)?;
            trak_box(
                tkhd_box(
                    1,
                    1000,
                    TrackKind::Video {
                        width: 320,
                        height: 240,
                    },
                )?,
                mdia,
            )
        }

        // The same two-pass build minimal_file() uses: a probe moov
        // with zeroed chunk offsets measures where mdat's payload
        // starts, then the real moov writes offsets pointing into it.
        let ftyp = ftyp_box(*b"isom", 512, &[*b"isom", *b"iso2", *b"mp42"]).expect("ftyp builds");
        let moov_probe = moov_box(
            mvhd_box(1000, 1000, 2).expect("mvhd builds"),
            vec![av01_trak(&[0, 0]).expect("the av01 trak builds")],
        )
        .expect("moov builds");
        let mdat_data_start =
            u32::try_from(ftyp.encoded_len() + moov_probe.encoded_len() + 8).expect("file fits");
        let moov = moov_box(
            mvhd_box(1000, 1000, 2).expect("mvhd builds"),
            vec![av01_trak(&[mdat_data_start, mdat_data_start + 5]).expect("the av01 trak builds")],
        )
        .expect("moov builds");
        assert_eq!(
            moov.encoded_len(),
            moov_probe.encoded_len(),
            "filling the chunk offsets must not change any box size"
        );

        let payload = vec![0xA5; 8]; // two (dummy) AV1 samples: 5 + 3 bytes
        let mut file = ftyp.to_bytes();
        file.extend_from_slice(&moov.to_bytes());
        file.extend_from_slice(&mdat_box(payload.clone()).expect("mdat builds").to_bytes());

        // The size walk: the top level is the progressive order and
        // every box declares exactly the bytes it spans.
        let top = walk_boxes(&file);
        let kinds: Vec<BoxType> = top.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, vec![*b"ftyp", *b"moov", *b"mdat"]);

        // The semantic round trip through mp4-core's reader.
        let parsed = Mp4File::parse(&file).expect("mp4-core must parse the av01 file");
        assert_eq!(parsed.tracks.len(), 1, "one video track and nothing else");
        let track = &parsed.tracks[0];
        assert_eq!(track.handler, HandlerType::Video);
        assert_eq!(track.header.track_id, 1);
        assert!(track.header.enabled && track.header.in_movie);
        assert_eq!(track.media.timescale, 90_000, "the video media timescale");
        assert_eq!(
            parsed.movie.as_ref().expect("mvhd parsed").timescale,
            1000,
            "the movie timescale"
        );

        // Dimensions: mp4-core's reader must treat the av01 entry as
        // video and read its width/height out of the entry payload.
        let top_level = parse_boxes(&file).expect("top boxes parse");
        let moov = &top_level[1];
        assert_eq!(
            read_video_dimensions_in(moov),
            Some((320, 240)),
            "mp4-core reads the av01 sample entry as a video track"
        );

        // The sample table: complete, two samples resolving into the
        // mdat at the stco offsets.
        let stbl = moov
            .children_of(*b"trak")
            .first()
            .expect("the av01 trak")
            .child(*b"mdia")
            .expect("mdia")
            .child(*b"minf")
            .expect("minf")
            .child(*b"stbl")
            .expect("stbl");
        let table = read_sample_table(stbl).expect("the av01 sample table reads");
        assert!(table.is_complete(), "every sample is placed");
        assert_eq!(table.sample_count, 2);
        assert_eq!(table.durations, vec![45_000, 45_000]);
        assert_eq!(table.sizes, vec![5, 3]);
        assert_eq!(
            table.sample_bytes(0, &file),
            Some(&payload[0..5]),
            "the stco offsets resolve av01 sample 0 inside mdat"
        );
        assert_eq!(
            table.sample_bytes(1, &file),
            Some(&payload[5..8]),
            "the stco offsets resolve av01 sample 1 inside mdat"
        );

        // The embedded av1C: a plain box (not a full box), the
        // config's wire form intact at the fixed offset after the
        // visual fields.
        let stsd = stbl.child(*b"stsd").expect("stsd");
        assert_eq!(stsd.children.len(), 1);
        let entry = &stsd.children[0];
        assert_eq!(entry.box_type, *b"av01");
        let av1c = parse_boxes(&entry.payload[78..]).expect("embedded av1C parses");
        assert_eq!(av1c.len(), 1);
        assert_eq!(av1c[0].box_type, *b"av1C");
        assert_eq!(
            av1c[0].payload,
            vec![
                0x81, 0x00, 0x00, 0x00, 0x0A, 0x0B, 0x01, 0x00, 0x09, 0x00, 0x00, 0x00
            ],
            "marker|version 0x81, profile 0/level 0, no presentation delay, the config OBUs"
        );
    }

    /// The size-recomputation guarantee, asserted off the wire with no
    /// parser at all: every box declares exactly the bytes it spans,
    /// every container equals 8 + the sum of its children, and the
    /// top-level sequence tiles the whole file — 28 (ftyp) + 1023
    /// (moov) + 24 (mdat) = 1075 bytes.
    #[test]
    fn serialized_sizes_recompute_at_every_level() {
        let file = minimal_file();

        assert_eq!(file.len(), 1075, "ftyp 28 + moov 1023 + mdat 24");
        let top = walk_boxes(&file);
        assert_eq!(top[0], (*b"ftyp", 28));
        assert_eq!(top[1], (*b"moov", 1023));
        assert_eq!(top[2], (*b"mdat", 24));

        // Inside moov (skipping its own 8-byte header): mvhd 108, then
        // traks of 491 (video) and 416 (audio) — each itself 8 + the
        // sum of its children, checked recursively by the walk.
        let moov = &file[28 + 8..28 + 1023];
        let moov_children = walk_boxes(moov);
        assert_eq!(moov_children[0], (*b"mvhd", 108));
        assert_eq!(moov_children[1], (*b"trak", 491));
        assert_eq!(moov_children[2], (*b"trak", 416));
    }

    /// mp4-core's `to_bytes` recomputes sizes regardless of the
    /// `Size` value stored in a hand-built tree: the containers built
    /// by this layer carry placeholder sizes until serialization, and
    /// the walk proves the *written* sizes are the recomputed ones.
    #[test]
    fn container_sizes_on_the_wire_match_their_children_not_placeholders() {
        let entry = opus_sample_entry(&stereo_opus_head()).expect("entry builds");
        let stsd = stsd_box(vec![entry]).expect("stsd builds");
        let stbl = stbl_box(vec![
            stsd,
            stts_box(&[(2, 960)]).expect("stts builds"),
            stsc_box(&[(1, 2, 1)]).expect("stsc builds"),
            stsz_box(&[4, 4]).expect("stsz builds"),
            stco_box(&[0, 0]).expect("stco builds"),
        ])
        .expect("stbl builds");

        // The in-memory tree holds placeholder sizes for containers…
        assert_eq!(stbl.size, mp4_core::Size::Fixed(8));

        // …and the wire form carries the recomputed, exact sizes:
        // stsd 71 (8 + 8 + 55), stbl 8 + 71 + 24 + 28 + 28 + 24 = 183.
        let bytes = stbl.to_bytes();
        assert_eq!(bytes.len(), 183);
        assert_eq!(&bytes[..4], &[0, 0, 0, 183][..], "stbl size recomputed");
        let children = walk_boxes(&bytes[8..]);
        assert_eq!(children[0], (*b"stsd", 71));
        assert_eq!(children[1], (*b"stts", 24));
        assert_eq!(children[2], (*b"stsc", 28));
        assert_eq!(children[3], (*b"stsz", 28));
        assert_eq!(children[4], (*b"stco", 24));
        assert_eq!(
            stbl.encoded_len(),
            u64::try_from(bytes.len()).expect("size fits"),
            "encoded_len agrees with to_bytes"
        );
    }
}
