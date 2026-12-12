//! The MP4 output stage of `convi` (task 4.2; requirements.md §3.1,
//! §3.2, §3.3, §5.1; design.md "Components and Interfaces" —
//! Mp4Muxer).
//!
//! Task 4.1 delivered the ISO-BMFF box layer in [`boxes`]; this
//! module builds the remux on top of it: [`Mp4Muxer`] assembles
//! tracks and samples into a progressive MP4, and [`remux`] turns
//! one opened WebM input into that MP4 — video packets pass through
//! byte-identical (§3.1), the audio stream survives alongside them
//! (§3.2), an input with no video stream fails with
//! [`ConviError::NoVideoStream`](crate::error::ConviError::NoVideoStream)
//! before any output exists (§3.3), and a video codec this subset
//! cannot write fails with
//! [`ConviError::UnsupportedCodec`](crate::error::ConviError::UnsupportedCodec)
//! (§5.1).
//!
//! # The remux decisions (and why)
//!
//! *Timescales.* Video tracks use 90 000 ticks/s — the ISO/VP-binding
//! convention, and exact for Matroska's millisecond ticks (1 ms = 90
//! ticks). Opus tracks use 48 000, which the Opus-in-ISOBMFF spec
//! mandates. A Vorbis→LPCM (`sowt`) track uses its own sample rate,
//! so one tick is exactly one PCM frame. The **movie** timescale
//! follows the audio track the Opus-in-ISOBMFF spec's edit-list
//! advice applies to ("proper timescale should be set ... for
//! sample-accurate trimming"): 48 000 for a file with an Opus track,
//! the `sowt` rate for one with LPCM, and 1 000 for a video-only
//! file.
//!
//! *Faststart.* Faststart means `moov` **before** `mdat`. Since
//! `mdat`'s chunk offsets depend on the `moov`'s size and `moov`'s
//! size depends only on fixed-width table entries, [`Mp4Muxer`]
//! buffers every sample in memory and `finalize` serializes
//! `ftyp` + `moov` + `mdat` into the writer in that order — the
//! design's `Mp4Muxer::new(w: impl Write)` signature honored with
//! the simplest faststart-correct writer model.
//!
//! *Sample durations.* Every sample's duration comes from the
//! presentation-timestamp deltas of the track's own packets:
//! Matroska's per-block durations are absent or zero in real WebM
//! recordings (the primary fixture's audio blocks carry `dur = 0`),
//! so the demuxer's own timeline is the only reliable source. The
//! final sample has no successor; it reuses the previous sample's
//! delta, and a single-sample track uses one tick — both standard
//! muxer practice, documented here because the wire says nothing.
//!
//! *Keyframes.* Symphonia 0.6's Matroska packets carry no keyframe
//! flag, so the remux reads each video packet's own frame marker:
//! VP8's frame-tag P bit (verified against the 0x9D 0x01 0x2A start
//! code), VP9's uncompressed-header `frame_marker`/`show_existing_
//! frame`/`frame_type` bits, and AV1's frame-OBU header. The MP4
//! `stss` table is written from exactly that.
//!
//! *The Opus edit list.* The Opus-in-ISOBMFF spec makes the
//! `dOps` PreSkip field informative and assigns the actual priming
//! trim to an edit list ("the Edit Box and the Edit List Box shall
//! be present"), with the spec's own example values
//! `media_time = 312` — the pre-skip, positive: playback starts
//! after the priming samples. Every Opus track with a nonzero
//! pre-skip therefore gets an `edts`/`elst` with that one entry
//! ([`boxes::elst_box`], added for exactly this). End-padding
//! trimming is **not** implemented: it would ride the Matroska
//! DiscardPadding element, which none of the committed fixtures
//! carries (symphonia reports `trim_end = 0` on every packet of
//! every fixture), so the plumbing would be untestable dead code;
//! the gap is that an input *with* end padding plays those extra
//! samples as trailing silence. The spec's roll group (`sgpd`
//! pre-roll) is likewise omitted: it governs seek-recovery pre-roll
//! distance, not correctness of the media itself, and task 6.2's
//! symphonia round-trip is the conformance gate the task names.
//!
//! *Vorbis audio.* Vorbis is not an MP4 codec; design.md routes it
//! through the existing decode path — [`AudioDecoder`]
//! (crate::audio) decodes the whole audio track to PCM, and the
//! remux writes it as a `sowt` (16-bit little-endian) track. That
//! decode consumes the input's packet stream, so the video pass
//! re-opens the same file through [`MediaInput::reopen`]
//! (crate::input) — the one seam this task adds to `input.rs`.
//!
//! *LPCM chunking.* Decoded audio arrives as one flat interleaved
//! `f32` buffer (the `PcmBuffer` contract), so per-decoded-packet
//! chunking is unavailable at this layer; each MP4 sample carries a
//! fixed **1024 PCM frames** instead — the standard audio-chunk
//! granularity players handle efficiently, and one that keeps the
//! sample tables small without inventing a giant single sample.
//!
//! *Negative first timestamps.* Matroska subtracts a track's codec
//! delay from its packets, so an Opus track's first packet can carry
//! a negative pts (the primary fixture's is −6 ms). The remux
//! normalizes audio to start at media time 0 — the edit list then
//! trims the pre-skip — while video pts pass through unchanged; a
//! negative *video* pts cannot be represented in an MP4 media
//! timeline and fails as a mux error.
//!
//! The whole pipeline is pure Rust over the crate's existing
//! dependencies: no `unsafe`, no new crates, video bytes untouched
//! from `mdat` back, and every failure mapped onto the existing
//! `ConviError` variants (task 1.4's rule).
//!
//! The module's non-test entry point exists as of task 5.2's wiring:
//! `main` → `convert()` → [`remux`], so the remux and everything it
//! drives is reachable from the binary's entry point, and the interim
//! module-level `allow(dead_code)` (the one `input.rs` and `audio.rs`
//! documented) is lifted. Task 4.2 had already *lifted* the equivalent
//! allow that used to sit on `pub mod boxes` — the box layer is
//! consumed here.

use std::io::Write;
use std::time::Duration;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_OPUS, CODEC_ID_VORBIS};
use symphonia::core::codecs::video::VideoCodecId;
use symphonia::core::codecs::video::well_known::extra_data::{
    VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG, VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG,
};
use symphonia::core::codecs::video::well_known::{
    CODEC_ID_AV1, CODEC_ID_THEORA, CODEC_ID_VP8, CODEC_ID_VP9,
};
use symphonia::core::formats::Track;
use symphonia::core::packet::Packet;
use symphonia::core::units::TimeBase;

use crate::audio::{AudioDecoder, PcmBuffer};
use crate::error::ConviError;
use crate::ui::Ui;
use crate::input::MediaInput;

use mp4_core::Box_;

use self::boxes::{Av1Config, Edit, OpusHead, VpConfig};

/// The box layer (task 4.1), now consumed by this module's remux
/// (the interim `allow(dead_code)` it carried until its caller
/// existed is lifted — moved to this module, whose caller is task
/// 5.1's dispatch).
pub mod boxes;

/// Identifies one track of an [`Mp4Muxer`]: the index of the track
/// as it was added.
pub(crate) type TrackId = usize;

/// The video codec of a track the muxer writes, carrying the media
/// parameters its sample entry needs (design.md's
/// `add_video_track(&mut self, codec: VideoCodec)` with the
/// `Vp8 | Vp9 | Av1` flavors; the payloads are where the entry's
/// dimensions and codec configuration come from — a unit-only enum
/// would leave the track half-described).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VideoCodec {
    /// VP8 (`vp08`), with its `vpcC` configuration.
    Vp8 {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// The `vpcC` fields (profile 0 for VP8, per the binding).
        config: VpConfig,
    },
    /// VP9 (`vp09`), with its `vpcC` configuration.
    Vp9 {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// The `vpcC` fields.
        config: VpConfig,
    },
    /// AV1 (`av01`), with its `av1C` configuration.
    Av1 {
        /// Display width in pixels.
        width: u16,
        /// Display height in pixels.
        height: u16,
        /// The `av1C` fields and config OBUs.
        config: Av1Config,
    },
}

/// The audio codec of a track the muxer writes (design.md's
/// `add_audio_track(&mut self, audio: AudioTrack)` with the
/// `Opus passthrough | Lpcm` handling).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AudioTrack {
    /// Opus packets passed through unchanged, with a `dOps` built
    /// from the WebM CodecPrivate's OpusHead.
    Opus {
        /// The parsed OpusHead — every field the `dOps` box carries.
        head: OpusHead,
    },
    /// Decoded PCM as 16-bit little-endian samples (`sowt`).
    Lpcm {
        /// The channel count.
        channels: u16,
        /// The sample rate in Hz (also the media timescale).
        sample_rate: u32,
    },
}

/// The timescale every video track uses (ISO/VP-binding convention;
/// exact for Matroska's millisecond ticks).
const VIDEO_TIMESCALE: u32 = 90_000;

/// The timescale every Opus track uses (Opus-in-ISOBMFF mandate).
const OPUS_TIMESCALE: u32 = 48_000;

/// The movie timescale of a video-only file.
const DEFAULT_MOVIE_TIMESCALE: u32 = 1_000;

/// PCM frames per `sowt` sample (the LPCM chunking decision).
const SOWT_FRAMES_PER_SAMPLE: usize = 1_024;

/// One accumulated sample of one track: its bytes (copied from the
/// demuxed packet — the video path's copy is byte-identical to the
/// WebM packet by construction), its presentation timestamp, and
/// whether it is a sync sample.
struct MuxSample {
    data: Vec<u8>,
    pts: Duration,
    keyframe: bool,
}

/// One track under construction: its media description plus the
/// samples written so far, in write order. All of a track's samples
/// form one chunk of the `mdat` `finalize` assembles — a chunk is
/// contiguous by definition, and the muxer keeps them that way by
/// concatenating per-track, not in the interleaved order packets
/// arrive.
enum MuxTrack {
    /// A video track; its samples are codec packets passed through
    /// unchanged (§3.1).
    Video {
        /// The codec and its media parameters.
        codec: VideoCodec,
        /// The sample entry, built once at `add_video_track` so a
        /// bad configuration fails before any sample is written.
        entry: Box_,
        /// The media timescale (90 kHz).
        timescale: u32,
    },
    /// An audio track: Opus packets passed through unchanged, or
    /// decoded PCM as `sowt` samples.
    Audio {
        /// The sample entry's kind: `Opus` passthrough or `sowt`
        /// LPCM.
        kind: AudioTrack,
        /// The sample entry, built once at `add_audio_track`.
        entry: Box_,
        /// The media timescale (48 kHz for Opus, the sample rate for
        /// `sowt`).
        timescale: u32,
    },
}

impl MuxTrack {
    /// The track's media timescale.
    fn timescale(&self) -> u32 {
        match self {
            Self::Video { timescale, .. } | Self::Audio { timescale, .. } => *timescale,
        }
    }
}

/// The MP4 muxer (design.md "Components and Interfaces"): tracks are
/// added, samples written, and `finalize` serializes the whole
/// progressive file with faststart into the writer `new` received.
pub(crate) struct Mp4Muxer<W: Write> {
    /// The output, untouched until `finalize` — faststart needs the
    /// whole file buffered anyway (moov before mdat), so nothing is
    /// written early.
    writer: W,
    /// The tracks in the order they were added (the `moov` order),
    /// each with its samples in write order.
    tracks: Vec<(MuxTrack, Vec<MuxSample>)>,
}

impl<W: Write> Mp4Muxer<W> {
    /// Create a muxer writing to `writer` (design.md:
    /// `Mp4Muxer::new(w: impl Write)`).
    pub(crate) fn new(writer: W) -> Self {
        Self {
            writer,
            tracks: Vec::new(),
        }
    }

    /// Add a video track (`Vp8 | Vp9 | Av1`, design.md) and return
    /// its track id. Video bytes written later pass through
    /// unchanged (§3.1).
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] if the sample entry cannot be built.
    pub(crate) fn add_video_track(&mut self, codec: VideoCodec) -> Result<TrackId, ConviError> {
        let entry = match &codec {
            VideoCodec::Vp8 {
                width,
                height,
                config,
            } => boxes::vp08_sample_entry(*width, *height, config)?,
            VideoCodec::Vp9 {
                width,
                height,
                config,
            } => boxes::vp09_sample_entry(*width, *height, config)?,
            VideoCodec::Av1 {
                width,
                height,
                config,
            } => boxes::av01_sample_entry(*width, *height, config)?,
        };
        self.tracks.push((
            MuxTrack::Video {
                codec,
                entry,
                timescale: VIDEO_TIMESCALE,
            },
            Vec::new(),
        ));
        Ok(self.tracks.len() - 1)
    }

    /// Add an audio track (`Opus` passthrough | `Lpcm`, design.md)
    /// and return its track id.
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] if the sample entry cannot be built.
    pub(crate) fn add_audio_track(&mut self, audio: AudioTrack) -> Result<TrackId, ConviError> {
        let entry = match &audio {
            AudioTrack::Opus { head } => boxes::opus_sample_entry(head)?,
            AudioTrack::Lpcm {
                channels,
                sample_rate,
            } => boxes::sowt_sample_entry(*channels, *sample_rate)?,
        };
        // The media timescale: 48 kHz for Opus (the Opus-in-ISOBMFF
        // mandate), the sample rate for LPCM (one tick is one frame).
        let timescale = match &audio {
            AudioTrack::Opus { .. } => OPUS_TIMESCALE,
            AudioTrack::Lpcm { sample_rate, .. } => *sample_rate,
        };
        self.tracks.push((
            MuxTrack::Audio {
                kind: audio,
                entry,
                timescale,
            },
            Vec::new(),
        ));
        Ok(self.tracks.len() - 1)
    }

    /// Write one sample of `track`: `data` copied verbatim (the
    /// video path's bytes reach the `mdat` untouched), at
    /// presentation timestamp `pts`, sync (`keyframe`) or not. The
    /// sample's duration is inferred at `finalize` from the
    /// timestamps of the track's samples.
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] if `track` is not a track this muxer
    /// returned, or the data is empty.
    pub(crate) fn write_sample(
        &mut self,
        track: TrackId,
        data: &[u8],
        pts: Duration,
        keyframe: bool,
    ) -> Result<(), ConviError> {
        let (_, samples) = self
            .tracks
            .get_mut(track)
            .ok_or_else(|| mux_error(format!("unknown MP4 track {track}")))?;
        if data.is_empty() {
            return Err(mux_error(
                "an empty sample cannot be written to an MP4 track".to_owned(),
            ));
        }
        samples.push(MuxSample {
            data: data.to_vec(),
            pts,
            keyframe,
        });
        Ok(())
    }

    /// Serialize `ftyp` + `moov` + `mdat` into the writer — faststart
    /// order, `moov` before `mdat` — and flush it.
    ///
    /// The layout is decided here because nothing else can: the
    /// chunk offsets point into the `mdat`, which starts after the
    /// `moov`, whose size depends only on fixed-width table entries —
    /// so the `moov` is built twice, once with zeroed offsets to
    /// measure where the `mdat` payload starts and once with the
    /// real offsets (the same two-pass construction task 4.1's
    /// round-trip test pins).
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] if no video track exists (the design's
    /// MP4 invariant), the timestamps are not monotone, or any box
    /// or field overflows; [`ConviError::Io`] if writing fails
    /// (§5.1).
    pub(crate) fn finalize(mut self) -> Result<(), ConviError> {
        // The design's MP4 invariant: at least one video track.
        if !self
            .tracks
            .iter()
            .any(|(track, _)| matches!(track, MuxTrack::Video { .. }))
        {
            return Err(mux_error(
                "an MP4 output needs at least one video track".to_owned(),
            ));
        }

        // The movie timescale follows the audio track the edit-list
        // advice applies to (48 kHz for Opus — sample-accurate
        // pre-skip trimming; the sowt rate for LPCM), else 1 000.
        let movie_timescale = self
            .tracks
            .iter()
            .find_map(|(track, _)| match track {
                MuxTrack::Audio {
                    kind: AudioTrack::Opus { .. },
                    ..
                } => Some(OPUS_TIMESCALE),
                MuxTrack::Audio {
                    kind: AudioTrack::Lpcm { sample_rate, .. },
                    ..
                } => Some(*sample_rate),
                MuxTrack::Video { .. } => None,
            })
            .unwrap_or(DEFAULT_MOVIE_TIMESCALE);

        // Analyze every track's samples into media ticks, stts
        // deltas, sizes, and its extent in the movie timescale.
        struct Analyzed {
            media: MuxTrack,
            samples: Vec<MuxSample>,
            sizes: Vec<u32>,
            sync_samples: Vec<u32>,
            stts_runs: Vec<(u32, u32)>,
            media_duration: u64,
            // Written with each track's first presentation tick, but
            // only the video movie-duration computation above reads
            // the *local* — before the struct is built — so the field
            // itself is write-only today. Kept under this narrowly
            // scoped allow (the task-5.2 lift of the module blanket)
            // as each track's record of its first tick: the natural
            // input to any future per-track timeline work.
            #[allow(dead_code)]
            first_tick: u64,
            movie_duration: u64,
            edit: Option<Edit>,
        }

        let mut analyzed = Vec::with_capacity(self.tracks.len());
        let tracks = std::mem::take(&mut self.tracks);
        for (media, samples) in tracks {
            let timescale = media.timescale();

            // Presentation timestamps in media ticks.
            let mut ticks = Vec::with_capacity(samples.len());
            for sample in &samples {
                ticks.push(duration_to_media_ticks(sample.pts, timescale)?);
            }

            // stts deltas: consecutive tick deltas, with the final
            // sample reusing the previous delta (no successor exists)
            // and a lone sample taking one tick.
            let mut deltas: Vec<u32> = Vec::with_capacity(samples.len());
            for pair in ticks.windows(2) {
                let delta = pair[1].checked_sub(pair[0]).ok_or_else(|| {
                    mux_error("sample timestamps must not go backwards".to_owned())
                })?;
                deltas.push(u32::try_from(delta).map_err(|_| {
                    mux_error("a sample duration overflows the stts field".to_owned())
                })?);
            }
            if !ticks.is_empty() {
                let last = deltas.last().copied().unwrap_or(1);
                deltas.push(last);
            }

            let media_duration: u64 = deltas.iter().map(|delta| u64::from(*delta)).sum();
            let first_tick = ticks.first().copied().unwrap_or(0);

            let sizes = samples
                .iter()
                .map(|sample| {
                    u32::try_from(sample.data.len())
                        .map_err(|_| mux_error("a sample exceeds the stsz size field".to_owned()))
                })
                .collect::<Result<Vec<u32>, _>>()?;

            // The keyframe table — video only, and only when the
            // stream actually has keyframes (an absent stss reads as
            // all-sync, the least-broken reading of a stream without
            // any).
            let sync_samples = match &media {
                MuxTrack::Video { .. } => samples
                    .iter()
                    .enumerate()
                    .filter(|(_, sample)| sample.keyframe)
                    .map(|(index, _)| {
                        u32::try_from(index + 1)
                            .expect("a sync sample number exceeds the stss field")
                    })
                    .collect(),
                MuxTrack::Audio { .. } => Vec::new(),
            };

            // Media ticks → movie ticks, rounded to nearest.
            let to_movie = |media_ticks: u64| -> Result<u64, ConviError> {
                let movie = (u128::from(media_ticks) * u128::from(movie_timescale)
                    + u128::from(timescale) / 2)
                    / u128::from(timescale);
                u64::try_from(movie).map_err(|_| {
                    mux_error("a track duration overflows the movie timescale".to_owned())
                })
            };

            // The track's extent in the movie timeline and, for an
            // Opus track with a pre-skip, the edit that trims it.
            let (movie_duration, edit) = match &media {
                MuxTrack::Video { .. } => (to_movie(first_tick + media_duration)?, None),
                MuxTrack::Audio {
                    kind: AudioTrack::Opus { head },
                    ..
                } => {
                    let pre_skip = u64::from(head.pre_skip);
                    if pre_skip > media_duration {
                        return Err(mux_error(
                            "the Opus pre-skip exceeds the track's media duration".to_owned(),
                        ));
                    }
                    let presentation = media_duration - pre_skip;
                    let edit = if pre_skip > 0 {
                        Some(Edit {
                            segment_duration: u32::try_from(to_movie(presentation)?).map_err(
                                |_| {
                                    mux_error(
                                        "the edit duration overflows the elst field".to_owned(),
                                    )
                                },
                            )?,
                            media_time: i32::try_from(pre_skip).map_err(|_| {
                                mux_error(
                                    "the pre-skip overflows the elst media_time field".to_owned(),
                                )
                            })?,
                        })
                    } else {
                        None
                    };
                    (to_movie(presentation)?, edit)
                }
                MuxTrack::Audio {
                    kind: AudioTrack::Lpcm { .. },
                    ..
                } => (to_movie(media_duration)?, None),
            };

            analyzed.push(Analyzed {
                media,
                samples,
                sizes,
                sync_samples,
                stts_runs: stts_runs(&deltas),
                media_duration,
                first_tick,
                movie_duration,
                edit,
            });
        }

        let movie_duration = analyzed
            .iter()
            .map(|track| track.movie_duration)
            .max()
            .unwrap_or(0);

        // The mdat payload: every track's samples, track by track —
        // each track forms one contiguous chunk, so each chunk
        // offset is where its first sample lands.
        let mut mdat_payload = Vec::new();
        let mut chunk_offsets = Vec::with_capacity(analyzed.len());
        for track in &mut analyzed {
            chunk_offsets.push(u64::try_from(mdat_payload.len()).expect("payload offsets fit u64"));
            for sample in &track.samples {
                mdat_payload.extend_from_slice(&sample.data);
            }
        }
        if u64::from(u32::MAX) < u64::try_from(mdat_payload.len()).expect("payload fits u64") + 8 {
            return Err(mux_error(
                "the media exceeds the 4 GiB a 32-bit mdat/stco layout can address".to_owned(),
            ));
        }

        // The movie header needs u32 fields; version-1 64-bit headers
        // are out of this subset's scope for the same reason 4.1
        // wrote `stco` over `co64`.
        let movie_duration = u32::try_from(movie_duration)
            .map_err(|_| mux_error("the movie duration overflows the mvhd field".to_owned()))?;
        let next_track_id =
            u32::try_from(analyzed.len() + 1).expect("track ids fit the mvhd field");

        // moov, twice: zeroed chunk offsets to measure the mdat
        // start, then the real offsets — identical sizes, since the
        // offsets are fixed-width u32 fields.
        let build_moov = |chunk_offsets: &[u32]| -> Result<Box_, ConviError> {
            let mut traks = Vec::with_capacity(analyzed.len());
            for (index, track) in analyzed.iter().enumerate() {
                let track_id = u32::try_from(index + 1).expect("track ids fit the tkhd field");

                // The sample tables. One chunk holds the whole track;
                // the description index is the first (only) stsd entry.
                let sample_count = u32::try_from(track.samples.len())
                    .map_err(|_| mux_error("a track exceeds the stsc sample count".to_owned()))?;
                let mut tables = vec![
                    boxes::stsd_box(vec![match &track.media {
                        MuxTrack::Video { entry, .. } | MuxTrack::Audio { entry, .. } => {
                            entry.clone()
                        }
                    }])?,
                    boxes::stts_box(&track.stts_runs)?,
                ];
                if matches!(track.media, MuxTrack::Video { .. }) && !track.sync_samples.is_empty() {
                    tables.push(boxes::stss_box(&track.sync_samples)?);
                }
                tables.push(boxes::stsc_box(&[(1, sample_count, 1)])?);
                tables.push(boxes::stsz_box(&track.sizes)?);
                tables.push(boxes::stco_box(&[chunk_offsets[index]])?);
                let stbl = boxes::stbl_box(tables)?;

                let (media_header, handler, kind) = match &track.media {
                    MuxTrack::Video { codec, .. } => {
                        let (width, height) = match codec {
                            VideoCodec::Vp8 { width, height, .. }
                            | VideoCodec::Vp9 { width, height, .. }
                            | VideoCodec::Av1 { width, height, .. } => (*width, *height),
                        };
                        (
                            boxes::vmhd_box()?,
                            *b"vide",
                            boxes::TrackKind::Video { width, height },
                        )
                    }
                    MuxTrack::Audio { .. } => {
                        (boxes::smhd_box()?, *b"soun", boxes::TrackKind::Audio)
                    }
                };
                let tkhd = boxes::tkhd_box(
                    track_id,
                    u32::try_from(track.movie_duration).map_err(|_| {
                        mux_error("a track duration overflows the tkhd field".to_owned())
                    })?,
                    kind,
                )?;
                let mdhd = boxes::mdhd_box(
                    track.media.timescale(),
                    u32::try_from(track.media_duration).map_err(|_| {
                        mux_error("a media duration overflows the mdhd field".to_owned())
                    })?,
                )?;
                let hdlr = boxes::hdlr_box(handler)?;
                let minf = boxes::minf_box(media_header, stbl)?;
                let mdia = boxes::mdia_box(mdhd, hdlr, minf)?;

                let trak = match track.edit {
                    Some(edit) => {
                        let elst = boxes::elst_box(&[edit])?;
                        let edts = boxes::edts_box(elst)?;
                        boxes::trak_box_with_edits(tkhd, edts, mdia)?
                    }
                    None => boxes::trak_box(tkhd, mdia)?,
                };
                traks.push(trak);
            }
            let mvhd = boxes::mvhd_box(movie_timescale, movie_duration, next_track_id)?;
            boxes::moov_box(mvhd, traks)
        };

        let ftyp = boxes::ftyp_box(*b"isom", 512, &[*b"isom", *b"iso2", *b"mp42"])?;
        let moov_probe = build_moov(&vec![0; analyzed.len()])?;
        let mdat_payload_start = ftyp.encoded_len() + moov_probe.encoded_len() + 8;
        let chunk_offsets = chunk_offsets
            .iter()
            .map(|offset| {
                u32::try_from(mdat_payload_start + offset)
                    .map_err(|_| mux_error("a chunk offset overflows the stco field".to_owned()))
            })
            .collect::<Result<Vec<u32>, _>>()?;
        let moov = build_moov(&chunk_offsets)?;
        // The offsets are fixed-width, so the second pass cannot have
        // changed the layout the first pass measured.
        debug_assert_eq!(moov.encoded_len(), moov_probe.encoded_len());

        let mdat = boxes::mdat_box(mdat_payload)?;
        let mut writer = self.writer;
        writer.write_all(&ftyp.to_bytes())?;
        writer.write_all(&moov.to_bytes())?;
        writer.write_all(&mdat.to_bytes())?;
        writer.flush()?;
        Ok(())
    }
}

/// Compress per-sample durations into stts runs of equal deltas
/// (ISO/IEC 14496-12 §8.6.1.2: the box stores runs, not samples).
fn stts_runs(deltas: &[u32]) -> Vec<(u32, u32)> {
    let mut runs = Vec::new();
    for &delta in deltas {
        match runs.last_mut() {
            Some((count, run_delta)) if *run_delta == delta => *count += 1,
            _ => runs.push((1, delta)),
        }
    }
    runs
}

// ===== the remux: WebM packets in, MP4 bytes out =====================

/// A `ConviError::Mux` with `detail` — the remux's shorthand.
fn mux_error(detail: String) -> ConviError {
    ConviError::Mux { detail }
}

/// The video codecs this subset writes to MP4 (design.md's
/// `Vp8 | Vp9 | Av1`).
enum VideoFlavor {
    /// VP8 (`vp08`).
    Vp8,
    /// VP9 (`vp09`).
    Vp9,
    /// AV1 (`av01`).
    Av1,
}

/// Map a demuxed video codec id onto the flavors this subset writes.
///
/// This is the §5.1 guard: a WebM video track whose codec is not one
/// of VP8/VP9/AV1 cannot be written to this crate's MP4 subset and
/// fails with
/// [`ConviError::UnsupportedCodec`](crate::error::ConviError::UnsupportedCodec),
/// naming the codec.
///
/// # Errors
///
/// [`ConviError::UnsupportedCodec`] for any other video codec.
fn video_flavor_for(id: VideoCodecId) -> Result<VideoFlavor, ConviError> {
    match id {
        CODEC_ID_VP8 => Ok(VideoFlavor::Vp8),
        CODEC_ID_VP9 => Ok(VideoFlavor::Vp9),
        CODEC_ID_AV1 => Ok(VideoFlavor::Av1),
        other => Err(ConviError::UnsupportedCodec {
            codec: video_codec_name(other),
        }),
    }
}

/// A video codec's user-facing name for the `UnsupportedCodec`
/// diagnostic (§5.1 names the codec). Well-known ids get their
/// conventional name; anything else is identified by its symphonia
/// id, which is better than an unnamed refusal.
fn video_codec_name(id: VideoCodecId) -> String {
    match id {
        CODEC_ID_THEORA => "theora".to_owned(),
        other => format!("{other}"),
    }
}

/// The video track's remux parameters: everything the sample entry
/// and the packet pass need, taken from the demuxed track once.
struct VideoPlan {
    /// The writable flavor (the §5.1 guard's output).
    flavor: VideoFlavor,
    /// The demuxed track's id — its packets are the video samples.
    track_id: u32,
    /// The track's timebase: packet pts values are in its ticks.
    time_base: TimeBase,
    /// Display width in pixels.
    width: u16,
    /// Display height in pixels.
    height: u16,
    /// The VP9 CodecPrivate's `(profile, level)` pair, when the WebM
    /// carried one (Matroska defines it as exactly those two bytes).
    vp9_profile_level: Option<(u8, u8)>,
    /// The AV1 `av1C` configuration, parsed from the CodecPrivate's
    /// sequence header (config OBUs carried verbatim).
    av1_config: Option<Av1Config>,
    /// The AV1 sequence header's `reduced_still_picture_header`, which
    /// decides how the frame OBUs' headers read.
    av1_reduced_still_picture_header: bool,
}

impl VideoPlan {
    /// Map a demuxed video track onto the remux's video parameters —
    /// the video side of the §5.1 guard plus the unusable-track
    /// failures (no codec parameters, no dimensions, no timebase).
    ///
    /// # Errors
    ///
    /// [`ConviError::UnsupportedCodec`] for an unwritable codec;
    /// [`ConviError::Mux`] for a track this subset cannot configure.
    fn from_track(track: &Track) -> Result<Self, ConviError> {
        let params = match &track.codec_params {
            Some(CodecParameters::Video(params)) => params,
            _ => {
                return Err(mux_error(
                    "the video track declares no usable codec parameters".to_owned(),
                ));
            }
        };
        let width = params
            .width
            .ok_or_else(|| mux_error("the video track declares no width".to_owned()))?;
        let height = params
            .height
            .ok_or_else(|| mux_error("the video track declares no height".to_owned()))?;
        let flavor = video_flavor_for(params.codec)?;
        let time_base = track
            .time_base
            .ok_or_else(|| mux_error("the video track declares no time base".to_owned()))?;

        // The WebM CodecPrivate, which symphonia files as tagged
        // extra data. VP9: the 2-byte profile/level pair. AV1: the
        // config OBUs, parsed now (the muxer's av1C needs the parsed
        // fields and the OBUs verbatim) — either bare, as the Matroska
        // binding specifies, or behind a 4-byte
        // AV1CodecConfigurationRecord, as the muxers behind real
        // captures write them (see [`av1_private_obus`]).
        let vp9_profile_level = match flavor {
            VideoFlavor::Vp9 => {
                match params
                    .extra_data
                    .iter()
                    .find(|extra| extra.id == VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG)
                {
                    Some(extra) if extra.data.len() == 2 => Some((extra.data[0], extra.data[1])),
                    Some(extra) => {
                        return Err(mux_error(format!(
                            "the VP9 CodecPrivate has {} bytes; expected the profile/level pair",
                            extra.data.len()
                        )));
                    }
                    None => None,
                }
            }
            _ => None,
        };
        let (av1_config, av1_reduced_still_picture_header) = match flavor {
            VideoFlavor::Av1 => {
                let private = params
                    .extra_data
                    .iter()
                    .find(|extra| extra.id == VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG)
                    .ok_or_else(|| {
                        mux_error(
                            "an AV1 track without its sequence-header CodecPrivate cannot be written"
                                .to_owned(),
                        )
                    })?;
                let (config_obus, initial_presentation_delay) = av1_private_obus(&private.data);
                let sequence = av1_sequence_header(config_obus)?;
                let config = Av1Config {
                    seq_profile: sequence.profile,
                    seq_level_idx_0: sequence.level_idx_0,
                    seq_tier_0: sequence.tier_0,
                    high_bitdepth: sequence.high_bitdepth,
                    twelve_bit: sequence.twelve_bit,
                    monochrome: sequence.monochrome,
                    chroma_subsampling_x: sequence.subsampling_x,
                    chroma_subsampling_y: sequence.subsampling_y,
                    chroma_sample_position: sequence.chroma_sample_position,
                    // The presentation delay is a property of the
                    // first decoded frames this remux cannot know —
                    // unless a configuration record in the
                    // CodecPrivate states it, which is the one shape
                    // that does.
                    initial_presentation_delay_present: initial_presentation_delay.is_some(),
                    initial_presentation_delay_minus_one: initial_presentation_delay.unwrap_or(0),
                    config_obus: config_obus.to_vec(),
                };
                (Some(config), sequence.reduced_still_picture_header)
            }
            _ => (None, false),
        };

        Ok(Self {
            flavor,
            track_id: track.id,
            time_base,
            width,
            height,
            vp9_profile_level,
            av1_config,
            av1_reduced_still_picture_header,
        })
    }

    /// The muxer's [`VideoCodec`]: the sample entry's parameters.
    ///
    /// `first_packet` is the first video packet's bytes, when any
    /// have been seen: a VP9 stream without a CodecPrivate (the
    /// fixtures' shape) has its profile read from the frame marker —
    /// the one place the bitstream states it — and falls back to
    /// profile 0 only for a track that never delivered a packet. The
    /// level is not in the bitstream at all; without a CodecPrivate
    /// the documented default 3.1 applies (readers do not gate
    /// playback on it, per the VP binding).
    fn video_codec(&self, first_packet: Option<&[u8]>) -> Result<VideoCodec, ConviError> {
        match self.flavor {
            VideoFlavor::Vp8 => Ok(VideoCodec::Vp8 {
                width: self.width,
                height: self.height,
                config: VpConfig::vp8_defaults(),
            }),
            VideoFlavor::Vp9 => {
                let (profile, level) = self
                    .vp9_profile_level
                    .unwrap_or_else(|| (first_packet.and_then(vp9_profile_of).unwrap_or(0), 31));
                Ok(VideoCodec::Vp9 {
                    width: self.width,
                    height: self.height,
                    config: VpConfig::vp9_defaults(profile, level),
                })
            }
            VideoFlavor::Av1 => Ok(VideoCodec::Av1 {
                width: self.width,
                height: self.height,
                config: self
                    .av1_config
                    .clone()
                    .ok_or_else(|| mux_error("the AV1 configuration vanished".to_owned()))?,
            }),
        }
    }

    /// Whether one of this track's packets is a sync sample, read
    /// from the codec's own frame marker (symphonia exposes no
    /// keyframe flag).
    fn is_keyframe(&self, data: &[u8]) -> bool {
        match self.flavor {
            VideoFlavor::Vp8 => vp8_is_keyframe(data),
            VideoFlavor::Vp9 => vp9_is_keyframe(data),
            VideoFlavor::Av1 => av1_is_keyframe(data, self.av1_reduced_still_picture_header),
        }
    }
}

/// The audio handling the remux applies to one demuxed audio track.
#[derive(Debug)]
enum AudioPlan {
    /// Opus passes through: packets go into the `mdat` unchanged,
    /// with the `dOps` built from the WebM CodecPrivate's OpusHead.
    Opus {
        /// The parsed OpusHead (the `dOps` fields).
        head: OpusHead,
        /// The demuxed track's id — its packets are the ones to pass
        /// through.
        track_id: u32,
        /// The track's timebase: packet pts values are in its ticks.
        time_base: TimeBase,
    },
    /// Vorbis decodes to LPCM (`sowt`) through the existing audio
    /// pipeline.
    Vorbis,
}

/// Map a demuxed audio track onto the remux's audio handling — the
/// audio side of the §5.1 codec guard: Opus passes through, Vorbis
/// decodes, anything else fails with `UnsupportedCodec`.
///
/// # Errors
///
/// [`ConviError::UnsupportedCodec`] for any audio codec but Opus and
/// Vorbis; [`ConviError::Mux`] for an Opus track whose CodecPrivate
/// is not a valid OpusHead.
fn audio_plan_for(track: &Track) -> Result<AudioPlan, ConviError> {
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(params)) => params,
        _ => {
            return Err(mux_error(
                "the audio track declares no usable codec parameters".to_owned(),
            ));
        }
    };
    match params.codec {
        CODEC_ID_OPUS => {
            let private = params.extra_data.as_deref().ok_or_else(|| {
                mux_error(
                    "an Opus track without its OpusHead CodecPrivate cannot be passed through"
                        .to_owned(),
                )
            })?;
            let head = OpusHead::from_opus_head_packet(private)?;
            let time_base = track
                .time_base
                .ok_or_else(|| mux_error("the audio track declares no time base".to_owned()))?;
            Ok(AudioPlan::Opus {
                head,
                track_id: track.id,
                time_base,
            })
        }
        CODEC_ID_VORBIS => Ok(AudioPlan::Vorbis),
        other => Err(ConviError::UnsupportedCodec {
            codec: other.to_string(),
        }),
    }
}

/// One packet read before its track's pass could consume it — the
/// packets demuxed ahead of the first video packet while the video
/// track's configuration still needed that packet. Held, then
/// written like any other.
struct HeldPacket {
    track_id: u32,
    pts: i64,
    data: Vec<u8>,
}

impl From<Packet> for HeldPacket {
    fn from(packet: Packet) -> Self {
        Self {
            track_id: packet.track_id,
            pts: packet.pts.get(),
            data: packet.data.into(),
        }
    }
}

/// Remux `input` into a progressive MP4 written to `w`: the video
/// track's packets pass through unchanged (§3.1), the audio track
/// survives alongside them (§3.2) — Opus passed through, Vorbis
/// decoded to LPCM — and the result parses back with both streams
/// intact.
///
/// The §3.3 guard runs first: an input with no video stream fails
/// with
/// [`ConviError::NoVideoStream`](crate::error::ConviError::NoVideoStream)
/// before any output byte exists. Video codec support is checked
/// next (§5.1): a video codec outside VP8/VP9/AV1 fails with
/// `UnsupportedCodec`.
///
/// # Errors
///
/// [`ConviError::NoVideoStream`] if the input has no video track
/// (§3.3); [`ConviError::UnsupportedCodec`] for an unwritable codec
/// (§5.1); [`ConviError::Decode`] if the Vorbis decode fails (§5.1);
/// [`ConviError::Mux`] for unusable track data; [`ConviError::Io`]
/// for input access failures; and whatever the muxer's own stages
/// report.
pub(crate) fn remux(
    input: &mut MediaInput,
    w: &mut impl Write,
    ui: &mut Ui,
) -> Result<(), ConviError> {
    // §3.3 — an MP4 output needs a video stream; fail before any
    // output could exist.
    let video_track = input.video_track().ok_or(ConviError::NoVideoStream)?;
    let video = VideoPlan::from_track(&video_track)?;

    let audio = match input.audio_track() {
        Some(track) => Some(audio_plan_for(&track)?),
        None => None,
    };

    let mut muxer = Mp4Muxer::new(w);
    match audio {
        // The one-pass shape: Opus packets pass through alongside the
        // video packets, in the order the container interleaves them.
        Some(AudioPlan::Opus { .. }) | None => {
            ui.begin_pass("remuxing video + audio", input.input_len());
            pass_interleaved(input, &video, audio.as_ref(), &mut muxer, ui)?
        }
        // Vorbis decodes through the existing audio pipeline, which
        // consumes the input's packet stream to its end — so the
        // video pass re-opens the same file for a second read. Each
        // pass gets its own labeled bar over the same file size.
        Some(AudioPlan::Vorbis) => pass_vorbis(input, &video, &mut muxer, ui)?,
    }
    ui.stage("writing the MP4 index");
    muxer.finalize()
}

/// Read packets until the first video packet arrives (or the stream
/// ends), holding every packet read ahead of it — the video track's
/// configuration may need that first packet (a VP9 stream without a
/// CodecPrivate states its profile only in the frame marker), and
/// no sample can be written before its track exists. The held
/// packets — and the first video packet itself — are the pass's
/// opening samples, in arrival order.
fn hold_until_first_video(
    input: &mut MediaInput,
    video: &VideoPlan,
) -> Result<(Option<HeldPacket>, Vec<HeldPacket>), ConviError> {
    let mut held = Vec::new();
    let mut first_video = None;
    while first_video.is_none() {
        match input.next_packet()? {
            None => break,
            Some(packet) if packet.track_id == video.track_id => {
                first_video = Some(HeldPacket::from(packet));
            }
            Some(packet) => held.push(HeldPacket::from(packet)),
        }
    }
    Ok((first_video, held))
}

/// Write one held or live packet: video packets pass through with
/// their pts and frame-marker keyframes; Opus packets pass through
/// normalized to start at media time 0 (Matroska subtracts codec
/// delay, so the first packet can carry a negative pts — §"Negative
/// first timestamps" above); every other track's packets are
/// skipped (this converter's pipelines carry one video and one
/// audio track).
fn write_packet<W: Write>(
    muxer: &mut Mp4Muxer<W>,
    video_id: TrackId,
    video: &VideoPlan,
    opus: Option<&AudioPlan>,
    opus_id: Option<TrackId>,
    opus_pts_base: &mut Option<i64>,
    packet: &HeldPacket,
) -> Result<(), ConviError> {
    if packet.track_id == video.track_id {
        if packet.pts < 0 {
            return Err(mux_error(format!(
                "a video packet carries pts {} — an MP4 media timeline cannot start before zero",
                packet.pts
            )));
        }
        let pts = ticks_to_duration(packet.pts as u64, video.time_base)?;
        return muxer.write_sample(video_id, &packet.data, pts, video.is_keyframe(&packet.data));
    }
    if let (
        Some(AudioPlan::Opus {
            track_id,
            time_base,
            ..
        }),
        Some(opus_id),
    ) = (opus, opus_id)
        && packet.track_id == *track_id
    {
        // The first audio packet defines the track's media zero;
        // every packet after it is relative to that.
        let base = opus_pts_base.get_or_insert(packet.pts);
        let relative = packet.pts - *base;
        if relative < 0 {
            return Err(mux_error(
                "the audio track's timestamps go backwards".to_owned(),
            ));
        }
        let pts = ticks_to_duration(relative as u64, *time_base)?;
        return muxer.write_sample(opus_id, &packet.data, pts, true);
    }
    Ok(())
}

/// The one-pass shape: video and Opus packets pass through in the
/// container's own interleaving.
fn pass_interleaved<W: Write>(
    input: &mut MediaInput,
    video: &VideoPlan,
    opus: Option<&AudioPlan>,
    muxer: &mut Mp4Muxer<W>,
    ui: &mut Ui,
) -> Result<(), ConviError> {
    let (first_video, held) = hold_until_first_video(input, video)?;
    let video_id = muxer.add_video_track(
        video.video_codec(first_video.as_ref().map(|packet| packet.data.as_slice()))?,
    )?;
    let opus_id = match opus {
        Some(AudioPlan::Opus { head, .. }) => {
            Some(muxer.add_audio_track(AudioTrack::Opus { head: head.clone() })?)
        }
        _ => None,
    };

    let mut opus_pts_base = None;
    for packet in &held {
        write_packet(
            muxer,
            video_id,
            video,
            opus,
            opus_id,
            &mut opus_pts_base,
            packet,
        )?;
    }
    // The first video packet: consumed early for the track's
    // configuration, written now in its stream position.
    if let Some(packet) = &first_video {
        write_packet(
            muxer,
            video_id,
            video,
            opus,
            opus_id,
            &mut opus_pts_base,
            packet,
        )?;
    }
    while let Some(packet) = input.next_packet()? {
        ui.set_bytes(input.bytes_consumed());
        let packet = HeldPacket::from(packet);
        write_packet(
            muxer,
            video_id,
            video,
            opus,
            opus_id,
            &mut opus_pts_base,
            &packet,
        )?;
    }
    Ok(())
}

/// The Vorbis shape: decode the whole audio track to PCM through the
/// existing audio pipeline (which drains the input's packets), write
/// it as `sowt` samples, then re-open the same file for the video
/// pass.
fn pass_vorbis<W: Write>(
    input: &mut MediaInput,
    video: &VideoPlan,
    muxer: &mut Mp4Muxer<W>,
    ui: &mut Ui,
) -> Result<(), ConviError> {
    // Pass one of two: the audio decode consumes the file's packets
    // front to back, with its own bar.
    ui.begin_pass("decoding Vorbis audio (pass 1 of 2)", input.input_len());
    let pcm = AudioDecoder::decode_audio_to_pcm(input, ui)?;
    let mut fresh = input.reopen()?;
    ui.begin_pass("remuxing video (pass 2 of 2)", fresh.input_len());

    let (first_video, held) = hold_until_first_video(&mut fresh, video)?;
    // Video first, then the LPCM track of the decode — the moov's
    // deterministic [video, audio] order, like every other file this
    // module writes.
    let video_id = muxer.add_video_track(
        video.video_codec(first_video.as_ref().map(|packet| packet.data.as_slice()))?,
    )?;
    let audio_id = muxer.add_audio_track(AudioTrack::Lpcm {
        channels: u16::try_from(pcm.channels())
            .map_err(|_| mux_error("the decoded audio has too many channels".to_owned()))?,
        sample_rate: pcm.sample_rate(),
    })?;
    write_sowt_samples(muxer, audio_id, &pcm)?;

    // The video pass over the fresh reader: audio packets were
    // consumed by the decode (and the sowt track is written), so only
    // video packets are carried.
    let mut opus_pts_base = None;
    for packet in &held {
        write_packet(
            muxer,
            video_id,
            video,
            None,
            None,
            &mut opus_pts_base,
            packet,
        )?;
    }
    // The first video packet, held while the track was configured.
    if let Some(packet) = &first_video {
        write_packet(
            muxer,
            video_id,
            video,
            None,
            None,
            &mut opus_pts_base,
            packet,
        )?;
    }
    while let Some(packet) = fresh.next_packet()? {
        ui.set_bytes(fresh.bytes_consumed());
        let packet = HeldPacket::from(packet);
        write_packet(
            muxer,
            video_id,
            video,
            None,
            None,
            &mut opus_pts_base,
            &packet,
        )?;
    }
    Ok(())
}

/// Write decoded PCM as `sowt` samples: [`SOWT_FRAMES_PER_SAMPLE`]
/// frames per MP4 sample, 16-bit little-endian, one sample's pts at
/// exactly its first frame index (the module's LPCM chunking
/// decision).
fn write_sowt_samples<W: Write>(
    muxer: &mut Mp4Muxer<W>,
    audio: TrackId,
    pcm: &PcmBuffer,
) -> Result<(), ConviError> {
    let channels = pcm.channels();
    let rate = pcm.sample_rate();
    if channels == 0 || rate == 0 {
        return Err(mux_error(
            "the decoded audio has no channels or no sample rate".to_owned(),
        ));
    }
    // One tick is one PCM frame: the media timescale is the rate.
    let frame_time_base = TimeBase::try_new(1, rate)
        .ok_or_else(|| mux_error("the decoded audio has no sample rate".to_owned()))?;
    let frames = pcm.samples().len() / channels;

    for chunk in (0..frames).step_by(SOWT_FRAMES_PER_SAMPLE) {
        let chunk_frames = SOWT_FRAMES_PER_SAMPLE.min(frames - chunk);
        let mut data = Vec::with_capacity(chunk_frames * channels * 2);
        for frame in chunk..chunk + chunk_frames {
            for channel in 0..channels {
                data.extend_from_slice(&pcm_sample_to_s16_le(
                    pcm.samples()[frame * channels + channel],
                ));
            }
        }
        let pts = ticks_to_duration(chunk as u64, frame_time_base)?;
        muxer.write_sample(audio, &data, pts, true)?;
    }
    Ok(())
}

// ===== codec bitstream reads the remux needs =========================

/// Whether a VP9 packet is a keyframe, read from its uncompressed
/// header (VP9 spec §6.2.1): the frame marker must be `0b10`, and —
/// with the profile bits (`profile_low_bit`, `profile_high_bit`, plus
/// one reserved bit when the profile is 3) — `show_existing_frame`
/// must be 0 and `frame_type` 0 (`KEY_FRAME`). Symphonia 0.6 exposes
/// no keyframe flag, so the marker bits are the source of truth.
pub(crate) fn vp9_is_keyframe(data: &[u8]) -> bool {
    let Some(profile) = vp9_profile_of(data) else {
        return false;
    };
    let Some(&byte) = data.first() else {
        return false;
    };
    // Profile 3 reads one reserved bit ahead of every field after
    // the profile, shifting the two this reads.
    let (show_existing_frame, frame_type) = if profile == 3 {
        (0x04, 0x02)
    } else {
        (0x08, 0x04)
    };
    byte & show_existing_frame == 0 && byte & frame_type == 0
}

/// The profile bits of a VP9 packet's uncompressed header
/// (`profile_high_bit << 1 | profile_low_bit`), or `None` when the
/// frame marker is not `0b10` (not a VP9 frame at all).
fn vp9_profile_of(data: &[u8]) -> Option<u8> {
    let &byte = data.first()?;
    if byte >> 6 != 0b10 {
        return None;
    }
    let low = (byte >> 5) & 1;
    let high = (byte >> 4) & 1;
    Some((high << 1) | low)
}

/// Whether a VP8 packet is a keyframe, read from its frame tag: bit 0
/// (the P bit) must be 0, and a keyframe must carry the VP8 start
/// code `0x9D 0x01 0x2A` at bytes 3..6 (packets too short to hold it
/// are not verifiable keyframes).
pub(crate) fn vp8_is_keyframe(data: &[u8]) -> bool {
    match data.first() {
        Some(&byte) if byte & 1 == 0 => {}
        _ => return false,
    }
    matches!(data.get(3..6), Some(&[0x9D, 0x01, 0x2A]))
}

/// The AV1 OBU types the remux reads (AV1 spec §5.3.1 / §6).
const OBU_SEQUENCE_HEADER: u8 = 1;
// Part of the spec's OBU-type vocabulary this block documents, but the
// OBU walker below skips types generically instead of matching names,
// so the temporal delimiter is never compared against — kept under
// this narrowly scoped allow (the task-5.2 lift of the module blanket)
// as documentation of the type space the walker passes through.
#[allow(dead_code)]
const OBU_TEMPORAL_DELIMITER: u8 = 2;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_FRAME: u8 = 6;

/// One OBU of an AV1 packet: its type and payload slice.
struct AvuObu<'a> {
    kind: u8,
    payload: &'a [u8],
}

/// Walk the OBUs of an AV1 packet (AV1 spec §5): the one-byte header
/// (forbidden bit, 4-bit type, extension flag, size-field flag), an
/// extension byte when flagged, then either a leb128 size bounding
/// the payload or the whole remainder as the payload.
///
/// # Errors
///
/// [`ConviError::Mux`] on a forbidden header bit, an unterminated
/// size field, or a payload overrunning its buffer.
fn av1_obus(data: &[u8]) -> Result<Vec<AvuObu<'_>>, ConviError> {
    let mut obus = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let header = rest[0];
        if header >> 7 != 0 {
            return Err(mux_error(
                "a forbidden AV1 OBU header bit is set".to_owned(),
            ));
        }
        let kind = (header >> 3) & 0x0F;
        let has_extension = header & 0x04 != 0;
        let has_size_field = header & 0x02 != 0;
        let mut offset = 1 + usize::from(has_extension);
        // The payload: size-field bounded, or the whole remainder.
        let payload_len = if has_size_field {
            let (len, consumed) = av1_leb128_size(&rest[offset..])?;
            offset += consumed;
            len
        } else {
            rest.len() - offset
        };
        let payload = rest
            .get(offset..offset + payload_len)
            .ok_or_else(|| mux_error("an AV1 OBU overruns its buffer".to_owned()))?;
        obus.push(AvuObu { kind, payload });
        rest = &rest[offset + payload_len..];
    }
    Ok(obus)
}

/// One leb128 OBU size: its value and the bytes it consumed.
fn av1_leb128_size(data: &[u8]) -> Result<(usize, usize), ConviError> {
    let mut value = 0usize;
    for (index, &byte) in data.iter().enumerate().take(8) {
        value |= usize::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, index + 1));
        }
    }
    Err(mux_error(
        "an AV1 OBU size field does not terminate".to_owned(),
    ))
}

/// An MSB-first bit reader over an OBU payload (AV1 syntax elements
/// read high bit first).
struct Av1BitReader<'a> {
    payload: &'a [u8],
    bit: usize,
}

impl<'a> Av1BitReader<'a> {
    fn new(payload: &'a [u8]) -> Self {
        Self { payload, bit: 0 }
    }

    /// Read `width` bits, MSB first.
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] when the payload ends mid-field.
    fn read(&mut self, width: u32) -> Result<u32, ConviError> {
        let mut value = 0;
        for _ in 0..width {
            let byte = *self
                .payload
                .get(self.bit / 8)
                .ok_or_else(|| mux_error("the AV1 sequence header is truncated".to_owned()))?;
            let bit = (byte >> (7 - self.bit % 8)) & 1;
            value = (value << 1) | u32::from(bit);
            self.bit += 1;
        }
        Ok(value)
    }

    /// Read one flag.
    fn flag(&mut self) -> Result<bool, ConviError> {
        Ok(self.read(1)? == 1)
    }

    /// Consume one unsigned exp-golomb value (`uvlc`): `k` zero bits,
    /// a one, then `k` bits (AV1 spec §4.8.4). The value itself is
    /// unused here — the fields this module needs are all fixed-bit.
    ///
    /// # Errors
    ///
    /// [`ConviError::Mux`] on truncation or an oversized code.
    fn skip_uvlc(&mut self) -> Result<(), ConviError> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return Err(mux_error("an AV1 uvlc value overflows".to_owned()));
            }
        }
        if zeros > 0 {
            self.read(zeros)?;
        }
        Ok(())
    }
}

/// The fields of an AV1 sequence header the `av1C` box needs (AOM
/// AV1 ISOBMFF binding §2.3.4: every field SHALL equal its sequence
/// header value), as parsed from the WebM CodecPrivate.
struct Av1Sequence {
    /// `seq_profile`.
    profile: u8,
    /// `seq_level_idx[0]`.
    level_idx_0: u8,
    /// `seq_tier[0]`.
    tier_0: bool,
    /// `high_bitdepth`.
    high_bitdepth: bool,
    /// `twelve_bit` (0 when the header omits it).
    twelve_bit: bool,
    /// `mono_chrome`.
    monochrome: bool,
    /// `subsampling_x`.
    subsampling_x: bool,
    /// `subsampling_y`.
    subsampling_y: bool,
    /// `chroma_sample_position` (2 bits on the wire).
    chroma_sample_position: u8,
    /// `reduced_still_picture_header` — also decides how a frame
    /// OBU's header reads (see [`av1_is_keyframe`]).
    reduced_still_picture_header: bool,
}

/// The config OBUs and presentation delay inside a WebM AV1 track's
/// CodecPrivate. The Matroska binding specifies bare config OBUs,
/// but the muxers behind real captures (YouTube's among them) store
/// the full MP4-style `AV1CodecConfigurationRecord` there instead:
/// marker(1)|version(7) = 0x81, then the profile/level, tier/bitdepth/
/// monochrome/subsampling, and presentation-delay bytes, then the
/// config OBUs (AOM AV1 ISOBMFF binding §2.3.1). No OBU header ever
/// sets its top bit — the AV1 forbidden_bit — so that bit tells the
/// two shapes apart. The delay is `Some(minus_one)` only for a
/// configuration record whose `initial_presentation_delay_present`
/// flag is set.
fn av1_private_obus(codec_private: &[u8]) -> (&[u8], Option<u8>) {
    let (&record, rest) = match codec_private.split_first() {
        Some(split) => split,
        None => return (codec_private, None),
    };
    if record != 0x81 {
        return (codec_private, None);
    }
    let delay = match rest.get(2) {
        Some(&byte) if byte & 0x10 != 0 => Some(byte & 0x0F),
        _ => None,
    };
    (rest.get(3..).unwrap_or(&[]), delay)
}

/// Parse the AV1 sequence header out of a WebM track's CodecPrivate
/// (AV1 spec §5.3.1, the fields the `av1C` box needs). The
/// CodecPrivate carries OBUs — typically a temporal delimiter before
/// the sequence header — so the OBUs are walked until the sequence
/// header OBU is found, and its payload is parsed with an MSB-first
/// bit reader: the operating-point and tool-flag fields are consumed
/// exactly as the spec sequences them, up to and including the color
/// config's subsampling fields.
///
/// # Errors
///
/// [`ConviError::Mux`] when no sequence header OBU is present or the
/// header runs off the end of the payload (a track whose
/// CodecPrivate cannot configure an `av1C` cannot be written).
fn av1_sequence_header(codec_private: &[u8]) -> Result<Av1Sequence, ConviError> {
    let sequence_obu = av1_obus(codec_private)?
        .into_iter()
        .find(|obu| obu.kind == OBU_SEQUENCE_HEADER)
        .ok_or_else(|| {
            mux_error("the AV1 CodecPrivate carries no sequence header OBU".to_owned())
        })?;
    let mut bits = Av1BitReader::new(sequence_obu.payload);

    let profile = bits.read(3)? as u8;
    // still_picture: consumed; a still-picture AV1 video track is not
    // a recording this subset needs to remux, and nothing downstream
    // reads the flag.
    let _still_picture = bits.flag()?;
    let reduced = bits.flag()?;

    let mut level_idx_0 = 0;
    let mut tier_0 = false;
    let mut decoder_model_info_present = false;
    let mut buffer_delay_length_minus_1 = 0u32;
    if !reduced {
        let timing_info_present = bits.flag()?;
        if timing_info_present {
            bits.read(32)?; // num_units_in_tick
            bits.read(32)?; // time_scale
            if bits.flag()? {
                // equal_picture_interval: num_ticks_per_picture_minus_1
                bits.skip_uvlc()?;
            }
            decoder_model_info_present = bits.flag()?;
            if decoder_model_info_present {
                // decoder_model_info(): the buffer delay length is
                // what operating_parameters_info's two delays are
                // sized by, so it is kept.
                buffer_delay_length_minus_1 = bits.read(5)?;
                bits.read(32)?; // num_units_in_decoding_tick
                bits.read(5)?; // buffer_removal_time_length_minus_1
                bits.read(5)?; // frame_presentation_time_length_minus_1
            }
        }
        let initial_display_delay_present = bits.flag()?;
        let operating_points_cnt_minus_1 = bits.read(5)?;
        for i in 0..=operating_points_cnt_minus_1 {
            // operating_point_idc: consumed; the decoder-model
            // present flag below is its own explicit f(1), not
            // inferred from this field.
            bits.read(12)?; // operating_point_idc[i]
            let level = bits.read(5)? as u8;
            let tier = level > 7 && bits.flag()?;
            if i == 0 {
                level_idx_0 = level;
                tier_0 = tier;
            }
            // §5.5.1: with decoder_model_info present, every
            // operating point carries decoder_model_present_for_this_
            // op as an explicit f(1); when set, operating_parameters_
            // info() (§5.5.3) follows — exactly two buffer delays of
            // buffer_delay_length_minus_1 + 1 bits each plus the
            // low-delay flag, with no syntax element between the
            // flag and the delays ("buffer model" is the prose name
            // of the HRD model, not a bitstream field).
            if decoder_model_info_present {
                let decoder_model_present = bits.flag()?;
                if decoder_model_present {
                    let delay_bits = buffer_delay_length_minus_1 + 1;
                    bits.read(delay_bits)?; // decoder_buffer_delay[i]
                    bits.read(delay_bits)?; // encoder_buffer_delay[i]
                    bits.flag()?; // low_delay_mode_flag[i]
                }
            }
            if initial_display_delay_present && bits.flag()? {
                bits.read(4)?; // initial_display_delay_minus_1[i]
            }
        }
    } else {
        level_idx_0 = bits.read(5)? as u8;
        tier_0 = false;
    }

    // Frame dimensions and the tool flags up to the color config:
    // consumed exactly as sequenced (none of them feed the av1C).
    let width_bits = bits.read(4)? + 1;
    let height_bits = bits.read(4)? + 1;
    bits.read(width_bits)?; // max_frame_width_minus_1
    bits.read(height_bits)?; // max_frame_height_minus_1
    // §5.5.1: a reduced still-picture header pins
    // frame_id_numbers_present_flag to 0 with no bit following; only
    // the full header reads the flag.
    let frame_id_numbers_present = !reduced && bits.flag()?;
    if frame_id_numbers_present {
        bits.read(4)?; // delta_frame_id_length_minus_2
        bits.read(3)?; // additional_frame_id_length_minus_1
    }
    bits.flag()?; // use_128x128_superblock
    if !reduced {
        bits.flag()?; // enable_filter_intra
        bits.flag()?; // enable_intra_edge_filter
        bits.flag()?; // enable_interintra_compound
        bits.flag()?; // enable_masked_compound
        bits.flag()?; // enable_warped_motion
        bits.flag()?; // enable_dual_filter
        let enable_order_hint = bits.flag()?;
        if enable_order_hint {
            bits.flag()?; // enable_jnt_comp
            bits.flag()?; // enable_ref_frame_mvs
            bits.read(3)?; // order_hint_bits_minus_1
        }
        if !bits.flag()? {
            bits.read(1)?; // seq_force_screen_content_tools
        }
        if !bits.flag()? {
            bits.read(1)?; // seq_force_integer_mv
        }
        bits.flag()?; // enable_superres
        bits.flag()?; // enable_cdef
        bits.flag()?; // enable_restoration
    }

    // color_config() — the fields the av1C's color byte packs.
    let high_bitdepth = bits.flag()?;
    let twelve_bit = profile == 2 && high_bitdepth && bits.flag()?;
    let monochrome = profile != 1 && bits.flag()?;
    let color_description_present = bits.flag()?;
    let (primaries, transfer, matrix) = if color_description_present {
        (
            bits.read(8)? as u8,
            bits.read(8)? as u8,
            bits.read(8)? as u8,
        )
    } else {
        (2, 2, 2) // unspecified (AV1 spec §6.4.2 defaults)
    };
    let (subsampling_x, subsampling_y, chroma_sample_position) = if monochrome {
        bits.flag()?; // color_range
        (true, true, 0) // subsampling 4:2:0, CSP_UNKNOWN
    } else if primaries == 1 && transfer == 13 && matrix == 0 {
        // sRGB with identity matrix: color_range is fixed at 1 and no
        // bits follow; profile 2 is excluded by a conformance
        // constraint (§6.4.2), so only 4:2:0 (profile 0) and 4:4:4
        // (profile 1) occur.
        match profile {
            0 => (true, true, 0),
            _ => (false, false, 0),
        }
    } else {
        bits.flag()?; // color_range
        match profile {
            1 => (false, false, 0), // 4:4:4
            2 => {
                let x = bits.flag()?;
                let y = x && bits.flag()?;
                (x, y, if x && y { bits.read(2)? as u8 } else { 0 })
            }
            _ => (true, true, bits.read(2)? as u8), // 4:2:0
        }
    };

    Ok(Av1Sequence {
        profile,
        level_idx_0,
        tier_0,
        high_bitdepth,
        twelve_bit,
        monochrome,
        subsampling_x,
        subsampling_y,
        chroma_sample_position,
        reduced_still_picture_header: reduced,
    })
}

/// Whether an AV1 packet is a keyframe, read from its first frame
/// OBU's uncompressed frame header (AV1 spec §5.7): with a reduced
/// still-picture header every frame is a key frame; otherwise
/// `show_existing_frame` must be 0 and `frame_type` 0
/// (`KEY_FRAME`).
pub(crate) fn av1_is_keyframe(data: &[u8], reduced_still_picture_header: bool) -> bool {
    let Ok(obus) = av1_obus(data) else {
        return false;
    };
    let Some(frame) = obus
        .iter()
        .find(|obu| matches!(obu.kind, OBU_FRAME_HEADER | OBU_FRAME))
    else {
        return false;
    };
    if reduced_still_picture_header {
        // frame_type is inferred KEY_FRAME (§5.7.1).
        return true;
    }
    let mut bits = Av1BitReader::new(frame.payload);
    if bits.flag().unwrap_or(true) {
        // show_existing_frame: an overlay of a previously decoded
        // frame, not a keyframe.
        return false;
    }
    matches!(bits.read(2), Ok(0)) // frame_type KEY_FRAME
}

// ===== time arithmetic ===============================================

/// Presentation ticks (in `time_base` units) as a [`Duration`]:
/// `ticks · numer / denom` seconds, rounded to the nearest
/// nanosecond.
///
/// # Errors
///
/// [`ConviError::Mux`] if the nanosecond count overflows `u64`
/// (beyond ~584 years of media).
fn ticks_to_duration(ticks: u64, time_base: TimeBase) -> Result<Duration, ConviError> {
    let nanos = (u128::from(ticks) * u128::from(time_base.numer.get()) * 1_000_000_000
        + u128::from(time_base.denom.get()) / 2)
        / u128::from(time_base.denom.get());
    let nanos = u64::try_from(nanos)
        .map_err(|_| mux_error("a timestamp overflows the MP4 timeline".to_owned()))?;
    Ok(Duration::from_nanos(nanos))
}

/// A [`Duration`] as media ticks of a track with `timescale` ticks
/// per second, rounded to the nearest tick. The WebM→MP4 path's
/// sources are millisecond-quantized, so the double rounding
/// (ticks→ns→ticks) is exact there.
///
/// # Errors
///
/// [`ConviError::Mux`] if the tick count overflows `u64`.
fn duration_to_media_ticks(pts: Duration, timescale: u32) -> Result<u64, ConviError> {
    let ticks = (pts.as_nanos() * u128::from(timescale) + 500_000_000) / 1_000_000_000;
    u64::try_from(ticks)
        .map_err(|_| mux_error("a timestamp overflows the track timescale".to_owned()))
}

/// One decoded `f32` sample as a `sowt` (16-bit little-endian) pair:
/// clamped to [-1, 1] and scaled by 32 767 (rounding to nearest).
fn pcm_sample_to_s16_le(sample: f32) -> [u8; 2] {
    let value = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
    value.to_le_bytes()
}

#[cfg(test)]
mod tests {
    //! Behavioral tests for the remux (task 4.2). The validation this
    //! task prescribes while symphonia's `isomp4` feature stays
    //! outside the crate's feature set (task 6.2 adds it for the
    //! round-trip gate): every remux output is parsed back with
    //! **mp4-core's own reader** (`Mp4File::parse`,
    //! `read_sample_table`, `read_video_dimensions_in`), the sample
    //! tables are proven to resolve into the `mdat`, and the
    //! serialized bytes are walked box by box — the same tiling
    //! guarantees task 4.1's tests pin — so correctness never rests
    //! on one reader. The fixtures are the committed WebM files of
    //! task 1.5, demuxed independently here so the expectations are
    //! the *container's* packets, not whatever the remux chose to
    //! write.

    use super::*;
    use std::path::PathBuf;

    use mp4_core::container::parse_boxes;
    use mp4_core::moov::{HandlerType, Mp4File, read_video_dimensions_in};
    use mp4_core::sample::read_sample_table;
    use mp4_core::{Box_, BoxType};
    use symphonia::core::audio::Channels;
    use symphonia::core::codecs::audio::AudioCodecParameters;
    use symphonia::core::codecs::audio::well_known::CODEC_ID_PCM_S16LE;
    use symphonia::core::codecs::video::well_known::CODEC_ID_THEORA;

    // -- shared fixtures ------------------------------------------------

    /// Path of a committed fixture (task 1.5) relative to the crate
    /// root.
    fn fixture_path(name: &str) -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
            .iter()
            .collect()
    }

    /// One independently demuxed packet of a fixture: the container's
    /// own view of its media, for byte-exact expectations.
    struct DemuxedPacket {
        track_id: u32,
        pts: i64,
        data: Vec<u8>,
    }

    /// Demux `fixture` straight through [`MediaInput`], recording every
    /// packet and the container's video/audio track ids — the
    /// expectations the remux is measured against.
    fn demux_fixture(fixture: &str) -> (Option<u32>, Option<u32>, Vec<DemuxedPacket>) {
        let mut input = MediaInput::open(&fixture_path(fixture))
            .unwrap_or_else(|error| panic!("the {fixture} fixture must open: {error}"));
        let video_id = input.video_track().map(|track| track.id);
        let audio_id = input.audio_track().map(|track| track.id);

        let mut packets = Vec::new();
        while let Some(packet) = input
            .next_packet()
            .unwrap_or_else(|error| panic!("the {fixture} fixture must demux: {error}"))
        {
            packets.push(DemuxedPacket {
                track_id: packet.track_id,
                pts: packet.pts.get(),
                data: packet.data.into(),
            });
        }
        (video_id, audio_id, packets)
    }

    /// The packets of `packets` belonging to `track_id`.
    fn packets_of(
        packets: &[DemuxedPacket],
        track_id: u32,
    ) -> impl Iterator<Item = &DemuxedPacket> {
        packets
            .iter()
            .filter(move |packet| packet.track_id == track_id)
    }

    /// Remux `fixture` into memory, panicking with the error if it
    /// fails.
    fn remux_fixture(fixture: &str) -> Vec<u8> {
        let mut input = MediaInput::open(&fixture_path(fixture))
            .unwrap_or_else(|error| panic!("the {fixture} fixture must open: {error}"));
        let mut out = Vec::new();
        remux(&mut input, &mut out, &mut Ui::disabled())
            .unwrap_or_else(|error| panic!("the {fixture} fixture must remux: {error}"));
        out
    }

    /// Walk a sequence of serialized boxes, asserting each one's
    /// declared size spans exactly its bytes, every known container
    /// tiles its payload exactly, and the sequence tiles its own
    /// window — task 4.1's size-recomputation walk, run over remux
    /// output. Returns (box type, offset, size) so callers can assert
    /// layout (faststart).
    fn walk_boxes(buf: &[u8], base: usize) -> Vec<(BoxType, usize, usize)> {
        let mut seen = Vec::new();
        let mut offset = 0;
        while offset < buf.len() {
            let header = &buf[offset..];
            assert!(header.len() >= 8, "truncated box header at {base}+{offset}");
            let size = usize::try_from(u32::from_be_bytes(
                header[..4].try_into().expect("size field"),
            ))
            .expect("box size fits the address space");
            let box_type: BoxType = header[4..8].try_into().expect("type field");
            assert!(size >= 8, "{box_type:?} size {size} below the header");
            assert!(
                offset + size <= buf.len(),
                "{box_type:?} at {base}+{offset} declares {size} bytes but only {} remain",
                buf.len() - offset
            );
            match &box_type {
                b"moov" | b"trak" | b"edts" | b"mdia" | b"minf" | b"stbl" | b"dinf" => {
                    walk_boxes(&buf[offset + 8..offset + size], base + offset + 8);
                }
                _ => {}
            }
            seen.push((box_type, base + offset, size));
            offset += size;
        }
        assert_eq!(offset, buf.len(), "boxes must tile their container exactly");
        seen
    }

    /// Parse the `stss` sync sample numbers out of a sample table.
    fn stss_entries(stbl: &Box_) -> Vec<u32> {
        let stss = stbl
            .child(*b"stss")
            .expect("a video track must carry its keyframe table");
        let count = u32::from_be_bytes(stss.payload[4..8].try_into().expect("count"));
        stss.payload[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .take(usize::try_from(count).expect("count fits"))
            .map(|entry| u32::from_be_bytes(*entry))
            .collect()
    }

    /// The `stbl` of the `index`-th `trak` inside a parsed `moov`.
    fn stbl_of(moov: &Box_, index: usize) -> Box_ {
        moov.children_of(*b"trak")
            .get(index)
            .unwrap_or_else(|| panic!("trak {index} must exist"))
            .child(*b"mdia")
            .expect("mdia")
            .child(*b"minf")
            .expect("minf")
            .child(*b"stbl")
            .expect("stbl")
            .clone()
    }

    /// The expected per-sample durations of a track whose packets
    /// carry `pts` (in its timebase's ticks, milliseconds for
    /// Matroska): consecutive deltas scaled into `timescale` ticks,
    /// with the final sample reusing the previous delta — the
    /// documented rule the muxer applies.
    fn expected_durations(pts: &[i64], ticks_per_pt: u32) -> Vec<u32> {
        if pts.len() == 1 {
            return vec![1];
        }
        let mut durations = Vec::with_capacity(pts.len());
        for pair in pts.windows(2) {
            let delta = (pair[1] - pair[0]).max(0) as u32;
            durations.push(delta * ticks_per_pt);
        }
        if let Some(&last) = durations.last() {
            durations.push(last);
        }
        durations
    }

    /// A typical WebM Opus track's OpusHead, as task 4.1's tests build
    /// it — and as the fixtures' CodecPrivate parses.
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

    // -- (a) the primary case: VP9 video + Opus audio --------------------

    /// §3.1 + §3.2 — remuxing `opus+vp9.webm` yields an MP4 with a
    /// VP9 video track and an Opus audio track, both sample tables
    /// resolving into the `mdat`, every video sample **byte-identical**
    /// to its WebM packet, dimensions and keyframe table matching the
    /// input, faststart layout, and the Opus track at the
    /// Opus-in-ISOBMFF 48 kHz timescale.
    #[test]
    fn remux_opus_vp9_yields_both_streams_with_video_bytes_unchanged() {
        let (video_id, audio_id, packets) = demux_fixture("opus+vp9.webm");
        let video_id = video_id.expect("the fixture has a video track");
        let audio_id = audio_id.expect("the fixture has an audio track");
        let expected_video: Vec<&DemuxedPacket> = packets_of(&packets, video_id).collect();
        let expected_audio: Vec<&DemuxedPacket> = packets_of(&packets, audio_id).collect();
        assert!(
            !expected_video.is_empty() && !expected_audio.is_empty(),
            "the fixture must carry packets of both tracks"
        );
        // The fixture's own truths, hardcoded so a broken parse can't
        // pass against itself: the first video frame is a VP9 keyframe
        // (marker 0x82, frame_type 0), and the OpusHead pre-skip is
        // 312 samples.
        assert!(vp9_is_keyframe(&expected_video[0].data));
        assert_eq!(stereo_opus_head().pre_skip, 312);

        let file = remux_fixture("opus+vp9.webm");

        // Layout: the boxes tile the file, and faststart holds —
        // moov strictly before mdat.
        let top = walk_boxes(&file, 0);
        let types: Vec<BoxType> = top.iter().map(|(ty, _, _)| *ty).collect();
        assert_eq!(types, vec![*b"ftyp", *b"moov", *b"mdat"]);
        let moov_offset = top[1].1;
        let mdat_offset = top[2].1;
        assert!(
            moov_offset < mdat_offset,
            "faststart: moov at {moov_offset} must precede mdat at {mdat_offset}"
        );

        // The semantic round trip through mp4-core's reader.
        let parsed = Mp4File::parse(&file).expect("mp4-core must parse the remuxed file");
        assert_eq!(parsed.tracks.len(), 2, "one video track + one audio track");
        let video = &parsed.tracks[0];
        assert_eq!(video.handler, HandlerType::Video, "the video track first");
        assert_eq!(video.header.track_id, 1);
        assert_eq!(video.media.timescale, 90_000, "the video media timescale");
        let audio = &parsed.tracks[1];
        assert_eq!(audio.handler, HandlerType::Audio);
        assert_eq!(
            audio.media.timescale, 48_000,
            "the Opus-in-ISOBMFF timescale"
        );
        // The movie timescale of a file with an Opus track: 48 kHz —
        // the "proper timescale" the edit-list trimming needs.
        let movie = parsed.movie.as_ref().expect("mvhd parsed");
        assert_eq!(movie.timescale, 48_000);

        // Video: dimensions, per-sample durations from the input's
        // own pts deltas, byte-identical samples, keyframe table.
        let moov = &parse_boxes(&file).expect("top boxes parse")[1];
        assert_eq!(
            read_video_dimensions_in(moov),
            Some((160, 240)),
            "the fixture's video dimensions"
        );
        let video_stbl = stbl_of(moov, 0);
        let video_table = read_sample_table(&video_stbl).expect("video sample table reads");
        assert!(video_table.is_complete(), "every video sample is placed");
        assert_eq!(video_table.sample_count, expected_video.len() as u32);
        let video_pts: Vec<i64> = expected_video.iter().map(|p| p.pts).collect();
        assert_eq!(
            video_table.durations,
            expected_durations(&video_pts, 90),
            "stts durations are the input's pts deltas (1 ms = 90 ticks)"
        );
        for (index, packet) in expected_video.iter().enumerate() {
            assert_eq!(
                video_table.sample_bytes(index, &file),
                Some(&packet.data[..]),
                "video sample {index} must be byte-identical to its WebM packet"
            );
        }
        let expected_sync: Vec<u32> = expected_video
            .iter()
            .enumerate()
            .filter(|(_, packet)| vp9_is_keyframe(&packet.data))
            .map(|(index, _)| u32::try_from(index + 1).expect("sample numbers fit"))
            .collect();
        let sync = stss_entries(&video_stbl);
        assert_eq!(sync, expected_sync, "stss lists the input's keyframes");
        assert_eq!(sync.first(), Some(&1), "sample 1 is the first keyframe");
        assert!(
            video_stbl.child(*b"stsd").expect("stsd").children[0].box_type == *b"vp09",
            "the video sample entry is vp09"
        );

        // Audio: Opus passed through unchanged, sample for sample.
        let audio_stbl = stbl_of(moov, 1);
        let audio_table = read_sample_table(&audio_stbl).expect("audio sample table reads");
        assert!(audio_table.is_complete());
        assert_eq!(audio_table.sample_count, expected_audio.len() as u32);
        let audio_pts: Vec<i64> = expected_audio.iter().map(|p| p.pts).collect();
        assert_eq!(
            audio_table.durations,
            expected_durations(&audio_pts, 48),
            "Opus durations are the input's pts deltas (1 ms = 48 ticks)"
        );
        for (index, packet) in expected_audio.iter().enumerate() {
            assert_eq!(
                audio_table.sample_bytes(index, &file),
                Some(&packet.data[..]),
                "Opus sample {index} must be byte-identical to its WebM packet"
            );
        }
        assert!(
            audio_stbl.child(*b"stss").is_none(),
            "audio carries no keyframe table"
        );
        // The Opus sample entry: 'Opus' with a dOps whose fields mirror
        // the WebM CodecPrivate's OpusHead (pre-skip 312, 48 kHz).
        let audio_entry = &audio_stbl.child(*b"stsd").expect("stsd").children[0];
        assert_eq!(audio_entry.box_type, *b"Opus");
        let dops = parse_boxes(&audio_entry.payload[28..]).expect("embedded dOps parses");
        assert_eq!(dops[0].box_type, *b"dOps");
        assert_eq!(dops[0].payload[0], 0, "dOps version 0");
        assert_eq!(&dops[0].payload[2..4], &[0x01, 0x38], "pre-skip 312");

        // The movie and track durations: the video extent (last pts +
        // its delta) vs. the Opus presentation (media duration minus
        // the pre-skip edit), both in the 48 kHz movie timescale.
        let video_durations = expected_durations(&video_pts, 90);
        let video_end_media: u64 = u64::from(video_pts[0].max(0) as u32) * 90
            + video_durations.iter().map(|d| u64::from(*d)).sum::<u64>();
        let video_end_movie = video_end_media * u64::from(movie.timescale) / 90_000;
        let audio_durations = expected_durations(&audio_pts, 48);
        let audio_presentation: u64 =
            audio_durations.iter().map(|d| u64::from(*d)).sum::<u64>() - 312;
        assert_eq!(
            video.header.duration_movie_timescale, video_end_movie,
            "the video track's movie extent"
        );
        assert_eq!(
            audio.header.duration_movie_timescale, audio_presentation,
            "the Opus track's movie extent is the pre-skip-trimmed duration"
        );
        assert_eq!(
            movie.duration_units,
            video_end_movie.max(audio_presentation),
            "mvhd duration is the longest track extent"
        );
    }

    // -- (b) the Vorbis path: VP8 video + decoded LPCM audio ------------

    /// §3.2 — remuxing `vorbis+vp8.webm` preserves the VP8 video track
    /// (byte-identical, keyframes intact) and turns the Vorbis audio
    /// track into a `sowt` LPCM track whose samples are the decoded
    /// PCM: 1024-frame chunks, sizes matching, first chunk's bytes
    /// matching the decode.
    #[test]
    fn remux_vorbis_vp8_yields_vp8_video_and_decoded_sowt_audio() {
        // The decoded PCM, independently produced through the
        // existing audio pipeline.
        let mut decode_input = MediaInput::open(&fixture_path("vorbis+vp8.webm"))
            .expect("the vorbis+vp8 fixture must open");
        let pcm = AudioDecoder::decode_audio_to_pcm(&mut decode_input, &mut Ui::disabled())
            .expect("the Vorbis track must decode");
        assert_eq!(pcm.sample_rate(), 44_100);
        assert_eq!(pcm.channels(), 2);
        let frames = pcm.samples().len() / pcm.channels();
        assert!(frames > 0, "the decode must produce PCM frames");

        let (video_id, audio_id, packets) = demux_fixture("vorbis+vp8.webm");
        let video_id = video_id.expect("the fixture has a video track");
        assert!(audio_id.is_some(), "the fixture has an audio track");
        let expected_video: Vec<&DemuxedPacket> = packets_of(&packets, video_id).collect();

        let file = remux_fixture("vorbis+vp8.webm");
        let parsed = Mp4File::parse(&file).expect("mp4-core must parse the remuxed file");
        assert_eq!(parsed.tracks.len(), 2);
        let video = &parsed.tracks[0];
        assert_eq!(video.handler, HandlerType::Video);
        let audio = &parsed.tracks[1];
        assert_eq!(audio.handler, HandlerType::Audio);

        let moov = &parse_boxes(&file).expect("top boxes parse")[1];
        assert_eq!(
            read_video_dimensions_in(moov),
            Some((720, 1080)),
            "the fixture's video dimensions"
        );

        // Video: VP8 passthrough, first frame a keyframe (the fixture's
        // first packet starts 0x50 with the 9D 01 2A start code).
        let video_stbl = stbl_of(moov, 0);
        let video_table = read_sample_table(&video_stbl).expect("video sample table reads");
        assert!(video_table.is_complete());
        assert_eq!(video_table.sample_count, expected_video.len() as u32);
        assert_eq!(
            video_table.sample_bytes(0, &file),
            Some(&expected_video[0].data[..]),
            "the first VP8 sample is byte-identical to its WebM packet"
        );
        assert_eq!(
            stss_entries(&video_stbl).first(),
            Some(&1),
            "the fixture's first VP8 frame is a keyframe"
        );
        assert!(
            video_stbl.child(*b"stsd").expect("stsd").children[0].box_type == *b"vp08",
            "the video sample entry is vp08"
        );

        // Audio: a sowt track of the decoded PCM. Timescale = sample
        // rate (one tick is one frame), 1024 frames per sample.
        let audio_stbl = stbl_of(moov, 1);
        let audio_table = read_sample_table(&audio_stbl).expect("audio sample table reads");
        assert!(audio_table.is_complete());
        assert_eq!(audio.media.timescale, 44_100, "sowt media timescale");
        let entry = &audio_stbl.child(*b"stsd").expect("stsd").children[0];
        assert_eq!(entry.box_type, *b"sowt");
        assert_eq!(&entry.payload[16..18], &[0, 2], "channel count 2");
        assert_eq!(
            &entry.payload[24..28],
            &(44_100u32 << 16).to_be_bytes(),
            "samplerate 44 100 as 16.16"
        );

        let full_chunks = frames / SOWT_FRAMES_PER_SAMPLE;
        let last_frames = frames % SOWT_FRAMES_PER_SAMPLE;
        let expected_count = full_chunks + usize::from(last_frames > 0);
        assert_eq!(audio_table.sample_count, expected_count as u32);
        let total_audio_bytes: u64 = audio_table.sizes.iter().map(|s| u64::from(*s)).sum();
        assert_eq!(
            total_audio_bytes as usize,
            frames * pcm.channels() * 2,
            "the whole decode ends up in the mdat, exactly once"
        );
        for (index, size) in audio_table.sizes.iter().enumerate() {
            let chunk_frames = if index < full_chunks {
                SOWT_FRAMES_PER_SAMPLE
            } else {
                last_frames
            };
            assert_eq!(
                *size as usize,
                chunk_frames * pcm.channels() * 2,
                "sowt sample {index} spans {chunk_frames} frames"
            );
        }

        // The first chunk's bytes are the decoded PCM, converted
        // sample for sample.
        let first_frames = SOWT_FRAMES_PER_SAMPLE.min(frames);
        let mut expected_first = Vec::with_capacity(first_frames * pcm.channels() * 2);
        for frame in 0..first_frames {
            for channel in 0..pcm.channels() {
                expected_first.extend_from_slice(&pcm_sample_to_s16_le(
                    pcm.samples()[frame * pcm.channels() + channel],
                ));
            }
        }
        assert_eq!(
            audio_table.sample_bytes(0, &file),
            Some(&expected_first[..]),
            "the first sowt sample is the decoded PCM as 16-bit LE"
        );

        // No edit list on a sowt track: PCM needs no trimming.
        let audio_trak = &moov.children_of(*b"trak")[1];
        assert!(
            audio_trak.child(*b"edts").is_none(),
            "LPCM tracks carry no edit list"
        );
        // The movie timescale of a file whose only edit-bearing
        // convention is the LPCM rate: the sowt rate itself.
        let movie = parsed.movie.as_ref().expect("mvhd parsed");
        assert_eq!(movie.timescale, 44_100);
    }

    // -- (c) video only ---------------------------------------------------

    /// §3.1 — remuxing video-only `vp9-only.webm` yields a video-only
    /// MP4: one VP9 track, every packet a sample, no audio track.
    #[test]
    fn remux_vp9_only_yields_a_video_only_mp4() {
        let (video_id, audio_id, packets) = demux_fixture("vp9-only.webm");
        let video_id = video_id.expect("the fixture has a video track");
        assert!(audio_id.is_none(), "the fixture is video-only");
        let expected_video: Vec<&DemuxedPacket> = packets_of(&packets, video_id).collect();

        let file = remux_fixture("vp9-only.webm");
        let parsed = Mp4File::parse(&file).expect("mp4-core must parse the remuxed file");
        assert_eq!(parsed.tracks.len(), 1, "a video track and nothing else");
        assert_eq!(parsed.tracks[0].handler, HandlerType::Video);
        assert_eq!(parsed.tracks[0].media.timescale, 90_000);

        let moov = &parse_boxes(&file).expect("top boxes parse")[1];
        assert_eq!(read_video_dimensions_in(moov), Some((1280, 720)));
        let stbl = stbl_of(moov, 0);
        let table = read_sample_table(&stbl).expect("video sample table reads");
        assert!(table.is_complete());
        assert_eq!(table.sample_count, expected_video.len() as u32);
        for (index, packet) in expected_video.iter().enumerate() {
            assert_eq!(
                table.sample_bytes(index, &file),
                Some(&packet.data[..]),
                "video sample {index} must be byte-identical to its WebM packet"
            );
        }
        let movie = parsed.movie.as_ref().expect("mvhd parsed");
        assert_eq!(movie.timescale, 1_000, "video-only movie timescale");
    }

    // -- (d) no video stream ----------------------------------------------

    /// §3.3 — remuxing the audio-only fixture fails with
    /// `NoVideoStream`, and nothing was written to the output.
    #[test]
    fn remux_of_an_audio_only_input_fails_with_no_video_stream() {
        let mut input = MediaInput::open(&fixture_path("opus-only.webm"))
            .expect("the opus-only fixture must open");
        let mut out = Vec::new();

        let result = remux(&mut input, &mut out, &mut Ui::disabled());

        match result {
            Err(ConviError::NoVideoStream) => {}
            Err(other) => panic!("expected NoVideoStream, got: {other:?}"),
            Ok(()) => panic!("an audio-only input must not remux to MP4"),
        }
        assert!(out.is_empty(), "no output may be produced on failure");
    }

    // -- (e) the codec guard ----------------------------------------------

    /// §5.1 — a video codec outside VP8/VP9/AV1 fails with
    /// `UnsupportedCodec`, naming the codec; so does an audio codec
    /// outside Opus/Vorbis. No fixture carries such a codec (the
    /// committed files are VP8/VP9/AV1-free and Opus/Vorbis), so the
    /// guard is unit-tested directly, per the task's note.
    #[test]
    fn unwritable_codecs_fail_with_unsupported_codec() {
        match video_flavor_for(CODEC_ID_THEORA) {
            Ok(_) => panic!("Theora must not be writable to this MP4 subset"),
            Err(ConviError::UnsupportedCodec { codec }) => {
                assert_eq!(codec, "theora", "the diagnostic names the codec");
            }
            Err(other) => panic!("expected UnsupportedCodec, got: {other:?}"),
        }

        // The audio side of the guard, over a synthetic PCM audio
        // track (a codec WebM carries but this MP4 subset does not).
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_PCM_S16LE)
            .with_sample_rate(48_000)
            .with_channels(Channels::Discrete(2));
        let mut track = Track::new(1);
        track.with_codec_params(CodecParameters::Audio(params));
        track.with_time_base(TimeBase::try_new(1, 1_000).expect("nonzero"));
        match audio_plan_for(&track) {
            Ok(_) => panic!("PCM audio must not be writable to this MP4 subset"),
            Err(ConviError::UnsupportedCodec { codec }) => {
                assert!(
                    codec.contains("pcm") || codec.contains("0x"),
                    "the diagnostic identifies the codec, got: {codec}"
                );
            }
            Err(other) => panic!("expected UnsupportedCodec, got: {other:?}"),
        }
    }

    // -- (f) faststart ----------------------------------------------------

    /// design.md — `finalize` writes `moov` before `mdat` (faststart
    /// is moov-first, not mdat-first), the boxes tile the file, and
    /// the samples land in the mdat where the tables say.
    #[test]
    fn finalize_places_moov_before_mdat() {
        let mut out = Vec::new();
        let vpcc = boxes::VpConfig::vp9_defaults(0, 30);
        {
            let mut muxer = Mp4Muxer::new(&mut out);
            let video = muxer
                .add_video_track(VideoCodec::Vp9 {
                    width: 1280,
                    height: 720,
                    config: vpcc,
                })
                .expect("the video track must be addable");
            muxer
                .write_sample(
                    video,
                    b"\x82\x49\x83\x42\x00",
                    Duration::from_millis(0),
                    true,
                )
                .expect("the first sample must be writable");
            muxer
                .write_sample(
                    video,
                    b"\x83\x49\x83\x42\x01",
                    Duration::from_millis(33),
                    false,
                )
                .expect("the second sample must be writable");
            muxer.finalize().expect("finalize must succeed");
        }

        let top = walk_boxes(&out, 0);
        let types: Vec<BoxType> = top.iter().map(|(ty, _, _)| *ty).collect();
        assert_eq!(types, vec![*b"ftyp", *b"moov", *b"mdat"]);
        assert!(top[1].1 < top[2].1, "moov must precede mdat (faststart)");

        let parsed = Mp4File::parse(&out).expect("the minimal file parses");
        assert_eq!(parsed.tracks.len(), 1);
        let moov = &parse_boxes(&out).expect("top boxes parse")[1];
        let stbl = stbl_of(moov, 0);
        let table = read_sample_table(&stbl).expect("sample table reads");
        assert_eq!(table.sample_count, 2);
        assert_eq!(table.sizes, vec![5, 5]);
        assert_eq!(
            table.sample_bytes(1, &out),
            Some(&b"\x83\x49\x83\x42\x01"[..]),
            "samples resolve into the mdat, in write order"
        );
    }

    // -- (g) the Opus edit list -------------------------------------------

    /// opus_in_isobmff — the Opus track carries an `edts`/`elst`
    /// trimming its pre-skip: media_time equals the OpusHead
    /// pre-skip (312 samples, positive — playback starts after the
    /// priming), and the segment duration is the media duration
    /// minus that trim. Video tracks and LPCM tracks carry no edit
    /// list.
    #[test]
    fn opus_pre_skip_is_trimmed_by_an_edit_list() {
        let file = remux_fixture("opus+vp9.webm");
        let moov = &parse_boxes(&file).expect("top boxes parse")[1];

        // The Opus track (the second trak) carries edts → elst.
        let audio_trak = &moov.children_of(*b"trak")[1];
        let elst = audio_trak
            .child(*b"edts")
            .expect("the Opus track must carry an edit box")
            .child(*b"elst")
            .expect("the edit box must carry the edit list");
        assert_eq!(elst.payload[0], 0, "elst version 0");
        assert_eq!(
            &elst.payload[4..8],
            &[0, 0, 0, 1][..],
            "exactly one edit segment"
        );
        let media_time = i32::from_be_bytes(elst.payload[12..16].try_into().expect("i32"));
        assert_eq!(media_time, 312, "media_time is the OpusHead pre-skip");
        assert_eq!(&elst.payload[16..18], &[0, 1][..], "media rate 1.0");

        // The segment duration: the track's mdhd duration minus the
        // trim, in the movie timescale (48 kHz here, so identical
        // ticks).
        let mdhd = audio_trak
            .child(*b"mdia")
            .expect("mdia")
            .child(*b"mdhd")
            .expect("mdhd");
        let media_duration =
            u32::from_be_bytes(mdhd.payload[16..20].try_into().expect("u32")) as u64;
        let segment_duration =
            u32::from_be_bytes(elst.payload[8..12].try_into().expect("u32")) as u64;
        assert_eq!(
            segment_duration,
            media_duration - 312,
            "the edit trims exactly the pre-skip from the presentation"
        );

        // The video track of the same file carries no edit box, and
        // neither does the video-only fixture.
        assert!(
            moov.children_of(*b"trak")[0].child(*b"edts").is_none(),
            "video tracks carry no edit list"
        );
        let video_only = remux_fixture("vp9-only.webm");
        let video_only_moov = &parse_boxes(&video_only).expect("top boxes parse")[1];
        assert!(
            video_only_moov.children_of(*b"trak")[0]
                .child(*b"edts")
                .is_none(),
            "a video-only file carries no edit list"
        );
    }

    // -- muxer invariants -------------------------------------------------

    /// design.md — an MP4 output needs at least one video track;
    /// finalizing an audio-only muxer fails as a mux error.
    #[test]
    fn finalizing_without_a_video_track_fails() {
        let mut out = Vec::new();
        let mut muxer = Mp4Muxer::new(&mut out);
        let audio = muxer
            .add_audio_track(AudioTrack::Opus {
                head: stereo_opus_head(),
            })
            .expect("the audio track must be addable");
        muxer
            .write_sample(audio, &[0xFC, 0x7D], Duration::ZERO, true)
            .expect("the sample must be writable");

        match muxer.finalize() {
            Err(ConviError::Mux { .. }) => {}
            Err(other) => panic!("expected Mux, got: {other:?}"),
            Ok(()) => panic!("a muxer without a video track must not finalize"),
        }
    }

    /// Writing a sample to a track the muxer never handed out fails
    /// as a mux error rather than indexing out of bounds.
    #[test]
    fn write_sample_rejects_an_unknown_track() {
        let mut out = Vec::new();
        let mut muxer = Mp4Muxer::new(&mut out);
        match muxer.write_sample(7, b"x", Duration::ZERO, true) {
            Err(ConviError::Mux { .. }) => {}
            Err(other) => panic!("expected Mux, got: {other:?}"),
            Ok(()) => panic!("an unknown track must not be writable"),
        }
    }

    // -- the codec bitstream reads ---------------------------------------

    /// The keyframe reads pin the exact bit positions against bytes
    /// taken from the fixtures' own packets: VP9's uncompressed
    /// header (marker `0b10`, profile bits, show_existing_frame,
    /// frame_type — with the profile-3 reserved bit) and VP8's frame
    /// tag (P bit, plus the keyframe start code).
    #[test]
    fn vp8_and_vp9_keyframes_read_the_frame_marker() {
        // VP9 keyframes: the fixtures' first frames start 0x82.
        assert!(vp9_is_keyframe(&[0x82, 0x49, 0x83, 0x42, 0x00]));
        // Inter frames set frame_type (bit 2 for profiles 0-2).
        assert!(!vp9_is_keyframe(&[0x86, 0x49, 0x83, 0x42, 0x00]));
        // Show-existing-frame overlays are not decodable keyframes.
        assert!(!vp9_is_keyframe(&[0x8A, 0x49, 0x83, 0x42, 0x00]));
        // A wrong frame marker is not a VP9 frame at all.
        assert!(!vp9_is_keyframe(&[0x12, 0x49, 0x83, 0x42, 0x00]));
        assert!(!vp9_is_keyframe(&[]));
        // Profile 3 shifts every field one bit: 0xB0 = marker 10,
        // profile bits 11, reserved 0, show_existing 0, frame_type 0.
        assert!(vp9_is_keyframe(&[0xB0, 0x49, 0x83, 0x42, 0x00]));

        assert_eq!(vp9_profile_of(&[0x82, 0x49]), Some(0));
        assert_eq!(vp9_profile_of(&[0xA2, 0x49]), Some(1));
        assert_eq!(vp9_profile_of(&[0x92, 0x49]), Some(2));
        assert_eq!(vp9_profile_of(&[0xB2, 0x49]), Some(3));
        assert_eq!(vp9_profile_of(&[0x12, 0x49]), None, "bad marker");

        // VP8: the fixture's first frame (0x50) with its start code.
        assert!(vp8_is_keyframe(&[0x50, 0x74, 0x07, 0x9D, 0x01, 0x2A]));
        // P bit set: an inter frame.
        assert!(!vp8_is_keyframe(&[0x51, 0x74, 0x07, 0x9D, 0x01, 0x2A]));
        // A claimed keyframe without the start code is not one.
        assert!(!vp8_is_keyframe(&[0x50, 0x74, 0x07, 0x9E, 0x01, 0x2A]));
        // Too short to verify the start code.
        assert!(!vp8_is_keyframe(&[0x50, 0x74, 0x07]));
        assert!(!vp8_is_keyframe(&[]));
    }

    /// A test-side MSB-first bit writer, so the AV1 fixtures are
    /// spelled exactly as the spec sequences them.
    struct TestBits {
        bytes: Vec<u8>,
        bit: u32,
    }

    impl TestBits {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                bit: 0,
            }
        }

        /// Write `value` in `width` bits, MSB first.
        fn put(&mut self, width: u32, value: u64) {
            for shift in (0..width).rev() {
                let bit = (value >> shift) & 1;
                if self.bit == 0 {
                    self.bytes.push(0);
                    self.bit = 8;
                }
                self.bit -= 1;
                if bit == 1 {
                    let last = self.bytes.len() - 1;
                    self.bytes[last] |= 1 << self.bit;
                }
            }
        }

        /// Wrap `payload` in a sequence-header OBU (type 1) with a
        /// size field.
        fn sequence_header_obu(&self) -> Vec<u8> {
            let mut obu = vec![0x0A, self.bytes.len() as u8];
            obu.extend_from_slice(&self.bytes);
            obu
        }
    }

    /// The AV1 sequence-header parse reads exactly the fields the
    /// `av1C` box needs, from headers spelled per the spec — the
    /// reduced still-picture form (with nonzero post-inference
    /// fields, so a phantom-bit desync cannot pass), the full one
    /// (operating points, tool flags, color config), and a full one
    /// with HRD/decoder-model signaling (timing info, decoder model
    /// info, operating_parameters_info's buffer delays and low-delay
    /// flag) — and it skips OBUs ahead of the sequence header the
    /// way a CodecPrivate carries them.
    #[test]
    fn av1_sequence_header_and_frame_markers_parse() {
        // A reduced still-picture header with **nonzero** fields after
        // the point where a misread sequence-header syntax would
        // desync (§5.5.1: a reduced header pins
        // frame_id_numbers_present_flag to 0 with *no bit following*,
        // and infers the tool flags). The 10-bit color config and
        // chroma_sample_position 2 make any 7-phantom-bit desync
        // (e.g. reading delta_frame_id_length_minus_2 +
        // additional_frame_id_length_minus_1 that the reduced form
        // never carries) read a wrong value and fail.
        let mut bits = TestBits::new();
        bits.put(3, 0); // seq_profile
        bits.put(1, 0); // still_picture
        bits.put(1, 1); // reduced_still_picture_header
        bits.put(5, 3); // seq_level_idx[0]
        bits.put(4, 3); // frame_width_bits_minus_1
        bits.put(4, 3); // frame_height_bits_minus_1
        bits.put(4, 9); // max_frame_width_minus_1
        bits.put(4, 9); // max_frame_height_minus_1
        // frame_id_numbers_present_flag: reduced → 0, no bit.
        bits.put(1, 0); // use_128x128_superblock
        // reduced → the tool flags are inferred 0, no bits.
        bits.put(1, 1); // high_bitdepth (10-bit; profile 0: no twelve_bit)
        bits.put(1, 0); // mono_chrome (profile != 1)
        bits.put(1, 1); // color_description_present_flag
        bits.put(8, 1); // color_primaries (BT.709)
        bits.put(8, 1); // transfer_characteristics
        bits.put(8, 1); // matrix_coefficients
        bits.put(1, 1); // color_range
        bits.put(2, 2); // chroma_sample_position (subsampling 4:2:0)
        bits.put(1, 1); // separate_uv_delta_q
        bits.put(1, 0); // film_grain_params_present
        let reduced = av1_sequence_header(&bits.sequence_header_obu())
            .expect("the reduced sequence header must parse");
        assert_eq!(reduced.profile, 0);
        assert_eq!(reduced.level_idx_0, 3);
        assert!(!reduced.tier_0);
        assert!(
            reduced.high_bitdepth,
            "10-bit: nonzero past the desync point"
        );
        assert!(!reduced.twelve_bit);
        assert!(!reduced.monochrome);
        assert!(reduced.subsampling_x && reduced.subsampling_y);
        assert_eq!(
            reduced.chroma_sample_position, 2,
            "CSP_VERTICAL: nonzero past the desync point"
        );
        assert!(reduced.reduced_still_picture_header);

        // A full header: profile 2, level 8 with tier 1, 10-bit,
        // 4:2:2 subsampling, color description present.
        let mut bits = TestBits::new();
        bits.put(3, 2); // seq_profile
        bits.put(1, 0); // still_picture
        bits.put(1, 0); // reduced_still_picture_header
        bits.put(1, 0); // timing_info_present_flag
        bits.put(1, 0); // initial_display_delay_present_flag
        bits.put(5, 0); // operating_points_cnt_minus_1
        bits.put(12, 0); // operating_point_idc[0]
        bits.put(5, 8); // seq_level_idx[0] (> 7: a tier bit follows)
        bits.put(1, 1); // seq_tier[0]
        bits.put(4, 3); // frame_width_bits_minus_1
        bits.put(4, 3); // frame_height_bits_minus_1
        bits.put(4, 9); // max_frame_width_minus_1
        bits.put(4, 9); // max_frame_height_minus_1
        bits.put(1, 0); // frame_id_numbers_present_flag
        bits.put(1, 0); // use_128x128_superblock
        bits.put(1, 0); // enable_filter_intra
        bits.put(1, 0); // enable_intra_edge_filter
        bits.put(1, 0); // enable_interintra_compound
        bits.put(1, 0); // enable_masked_compound
        bits.put(1, 0); // enable_warped_motion
        bits.put(1, 0); // enable_dual_filter
        bits.put(1, 1); // enable_order_hint
        bits.put(1, 0); // enable_jnt_comp
        bits.put(1, 0); // enable_ref_frame_mvs
        bits.put(3, 7); // order_hint_bits_minus_1
        bits.put(1, 0); // seq_choose_screen_content_tools
        bits.put(1, 0); // seq_force_screen_content_tools
        bits.put(1, 0); // seq_choose_integer_mv
        bits.put(1, 0); // seq_force_integer_mv
        bits.put(1, 0); // enable_superres
        bits.put(1, 0); // enable_cdef
        bits.put(1, 0); // enable_restoration
        bits.put(1, 1); // high_bitdepth
        bits.put(1, 0); // twelve_bit (profile 2 + high bitdepth)
        bits.put(1, 0); // mono_chrome (profile != 1)
        bits.put(1, 1); // color_description_present_flag
        bits.put(8, 1); // color_primaries (BT.709)
        bits.put(8, 1); // transfer_characteristics
        bits.put(8, 1); // matrix_coefficients
        bits.put(1, 0); // color_range
        bits.put(1, 0); // subsampling_x (profile 2: read)
        bits.put(1, 0); // subsampling_y (not read when x == 0)
        bits.put(1, 0); // separate_uv_delta_q
        bits.put(1, 0); // film_grain_params_present
        let full = av1_sequence_header(&bits.sequence_header_obu())
            .expect("the full sequence header must parse");
        assert_eq!(full.profile, 2);
        assert_eq!(full.level_idx_0, 8);
        assert!(full.tier_0);
        assert!(full.high_bitdepth);
        assert!(!full.twelve_bit);
        assert!(!full.monochrome);
        assert!(!full.subsampling_x && !full.subsampling_y);
        assert!(!full.reduced_still_picture_header);

        // A temporal delimiter ahead of the sequence header — how
        // CodecPrivate often carries it — is skipped.
        let mut with_delimiter = vec![0x12, 0x00];
        with_delimiter.extend_from_slice(&bits.sequence_header_obu());
        assert!(
            av1_sequence_header(&with_delimiter)
                .expect("the delimiter-skipping parse must succeed")
                .profile
                == 2
        );

        // A full header with HRD/decoder-model signaling: timing
        // info present, decoder_model_info present, and an operating
        // point that carries decoder_model_present_for_this_op = 1
        // — so operating_parameters_info() follows (§5.5.3, called
        // from §5.5.1's operating point loop): two buffer delays of
        // buffer_delay_length_minus_1+1 bits each and the low-delay
        // flag. The post-branch fields are nonzero and distinct so a
        // parser that infers the present flag instead of reading its
        // f(1) bit — or invents syntax elements between the flag and
        // the delays — desyncs and reads
        // garbage here.
        let mut bits = TestBits::new();
        bits.put(3, 0); // seq_profile
        bits.put(1, 0); // still_picture
        bits.put(1, 0); // reduced_still_picture_header
        bits.put(1, 1); // timing_info_present_flag
        bits.put(32, 1_000); // num_units_in_tick
        bits.put(32, 60_000); // time_scale
        bits.put(1, 1); // equal_picture_interval
        bits.put(1, 1); // num_ticks_per_picture_minus_1: uvlc 0 ("1")
        bits.put(1, 1); // decoder_model_info_present_flag
        bits.put(5, 4); // buffer_delay_length_minus_1 (n = 5)
        bits.put(32, 1_000); // num_units_in_decoding_tick
        bits.put(5, 5); // buffer_removal_time_length_minus_1
        bits.put(5, 5); // frame_presentation_time_length_minus_1
        bits.put(1, 1); // initial_display_delay_present_flag
        bits.put(5, 0); // operating_points_cnt_minus_1
        bits.put(12, 0); // operating_point_idc[0]
        bits.put(5, 4); // seq_level_idx[0] (≤ 7: no tier bit)
        bits.put(1, 1); // decoder_model_present_for_this_op[0]
        bits.put(5, 7); // decoder_buffer_delay[0] (n = 5 bits)
        bits.put(5, 9); // encoder_buffer_delay[0]
        bits.put(1, 1); // low_delay_mode_flag[0]
        bits.put(1, 1); // initial_display_delay_present_for_this_op[0]
        bits.put(4, 3); // initial_display_delay_minus_1[0]
        bits.put(4, 3); // frame_width_bits_minus_1
        bits.put(4, 3); // frame_height_bits_minus_1
        bits.put(4, 9); // max_frame_width_minus_1
        bits.put(4, 9); // max_frame_height_minus_1
        bits.put(1, 0); // frame_id_numbers_present_flag (read: not reduced)
        bits.put(1, 0); // use_128x128_superblock
        bits.put(1, 1); // enable_filter_intra
        bits.put(1, 0); // enable_intra_edge_filter
        bits.put(1, 0); // enable_interintra_compound
        bits.put(1, 0); // enable_masked_compound
        bits.put(1, 0); // enable_warped_motion
        bits.put(1, 0); // enable_dual_filter
        bits.put(1, 0); // enable_order_hint (→ no jnt/ref/order bits)
        bits.put(1, 0); // seq_choose_screen_content_tools
        bits.put(1, 0); // seq_force_screen_content_tools
        bits.put(1, 0); // seq_choose_integer_mv
        bits.put(1, 0); // seq_force_integer_mv
        bits.put(1, 0); // enable_superres
        bits.put(1, 0); // enable_cdef
        bits.put(1, 0); // enable_restoration
        bits.put(1, 1); // high_bitdepth (10-bit; profile 0: no twelve_bit)
        bits.put(1, 0); // mono_chrome
        bits.put(1, 1); // color_description_present_flag
        bits.put(8, 9); // color_primaries (BT.2020)
        bits.put(8, 16); // transfer_characteristics (PQ)
        bits.put(8, 9); // matrix_coefficients
        bits.put(1, 1); // color_range
        bits.put(2, 2); // chroma_sample_position (subsampling 4:2:0)
        bits.put(1, 1); // separate_uv_delta_q
        bits.put(1, 0); // film_grain_params_present
        let hrd = av1_sequence_header(&bits.sequence_header_obu())
            .expect("the decoder-model sequence header must parse");
        assert_eq!(hrd.profile, 0);
        assert_eq!(hrd.level_idx_0, 4);
        assert!(!hrd.tier_0);
        assert!(
            hrd.high_bitdepth,
            "10-bit: nonzero past the decoder-model branch"
        );
        assert!(!hrd.twelve_bit);
        assert!(!hrd.monochrome);
        assert!(hrd.subsampling_x && hrd.subsampling_y);
        assert_eq!(
            hrd.chroma_sample_position, 2,
            "CSP_VERTICAL: nonzero past the decoder-model branch"
        );
        assert!(!hrd.reduced_still_picture_header);

        // Garbage is refused rather than half-parsed.
        assert!(
            matches!(
                av1_sequence_header(&[0x12, 0x00]),
                Err(ConviError::Mux { .. })
            ),
            "a CodecPrivate without a sequence header must fail"
        );

        // Frame markers: with a reduced still-picture header every
        // frame is a key frame; otherwise the frame OBU's
        // show_existing_frame and frame_type decide.
        let frame_obu = |payload: u8| -> Vec<u8> { vec![0x32, 0x01, payload] };
        assert!(av1_is_keyframe(&frame_obu(0x00), true));
        assert!(av1_is_keyframe(&frame_obu(0x00), false), "frame_type 0");
        assert!(
            !av1_is_keyframe(&frame_obu(0x80), false),
            "show_existing_frame overlays are not keyframes"
        );
        assert!(
            !av1_is_keyframe(&frame_obu(0x20), false),
            "frame_type 1 (inter) is not a keyframe"
        );
        // A temporal delimiter ahead of the frame OBU is skipped.
        let mut packet = vec![0x12, 0x00];
        packet.extend_from_slice(&frame_obu(0x00));
        assert!(av1_is_keyframe(&packet, false));
    }

    /// A CodecPrivate shaped the way the muxers behind real captures
    /// write it — the 4-byte `AV1CodecConfigurationRecord` in front of
    /// the sequence-header OBU — splits into the record's config OBUs
    /// and presentation delay, and parses to fields that agree with
    /// the record (AOM AV1 ISOBMFF binding §2.3.4). The record's
    /// marker bit is the OBU forbidden_bit: parsing the private as
    /// bare OBUs fails on it, which is exactly how the real-world
    /// validation run (task 6.3) surfaced the shape. The bytes are a
    /// real YouTube AV1 capture's CodecPrivate (3840x2160, profile 0,
    /// level_idx 12, 8-bit 4:2:0, no delay).
    #[test]
    fn av1_codec_private_with_config_record_prefix_parses() {
        let private: &[u8] = &[
            0x81, 0x0C, 0x0C, 0x00, // AV1CodecConfigurationRecord
            0x0A, 0x0F, // sequence-header OBU with a size field: 15 bytes
            0x00, 0x00, 0x00, 0x62, 0xEF, 0xBF, 0xE1, 0xBC, 0xC2, 0xFD, 0x10, 0x10, 0x10, 0x10,
            0x40,
        ];
        let (obus, delay) = av1_private_obus(private);
        assert_eq!(obus.len(), 17, "the record's 4 bytes are stripped");
        assert_eq!(delay, None, "the record's delay flag is clear");
        let sequence =
            av1_sequence_header(obus).expect("the real capture's sequence header must parse");
        assert_eq!(sequence.profile, 0);
        assert_eq!(sequence.level_idx_0, 12, "the record's level agrees");
        assert!(!sequence.tier_0);
        assert!(!sequence.high_bitdepth);
        assert!(!sequence.monochrome);
        assert!(
            sequence.subsampling_x && sequence.subsampling_y,
            "the record's 4:2:0 agrees"
        );
        assert!(!sequence.reduced_still_picture_header);

        // A record that states a presentation delay hands it through.
        let (obus, delay) = av1_private_obus(&[0x81, 0x0C, 0x0C, 0x13, 0x0A, 0x01, 0x00]);
        assert_eq!(obus, &[0x0A, 0x01, 0x00]);
        assert_eq!(delay, Some(3), "the delay nibble is minus-one");

        // A bare-OBUs CodecPrivate (the fixtures' shape) is untouched.
        let bare = [0x12, 0x00, 0x0A, 0x01, 0x00];
        let (obus, delay) = av1_private_obus(&bare);
        assert_eq!(obus, bare.as_slice());
        assert_eq!(delay, None);
    }

    // -- time and sample conversions --------------------------------------

    /// The tick arithmetic is exact where the WebM sources are
    /// millisecond-quantized: 1 ms is 90 video ticks, 48 Opus ticks,
    /// and a `sowt` chunk boundary converts back to its own frame
    /// index.
    #[test]
    fn time_conversions_round_trip_track_ticks_exactly() {
        let milliseconds = TimeBase::try_new(1, 1_000).expect("nonzero");
        assert_eq!(
            ticks_to_duration(5, milliseconds).expect("converts"),
            Duration::from_millis(5)
        );
        assert_eq!(
            duration_to_media_ticks(Duration::from_millis(5), 90_000).expect("converts"),
            450
        );
        assert_eq!(
            duration_to_media_ticks(Duration::from_millis(21), 48_000).expect("converts"),
            1_008
        );

        let pcm_rate = TimeBase::try_new(1, 44_100).expect("nonzero");
        for chunk in [0u64, 1, 7, 100] {
            let pts = ticks_to_duration(chunk * 1_024, pcm_rate).expect("converts");
            assert_eq!(
                duration_to_media_ticks(pts, 44_100).expect("converts"),
                chunk * 1_024,
                "sowt chunk {chunk} starts at exactly {chunk}x1024 frames"
            );
        }
    }

    /// The `sowt` conversion: clamped to [-1, 1], scaled by 32 767,
    /// little-endian.
    #[test]
    fn pcm_samples_convert_to_clamped_s16_le() {
        assert_eq!(pcm_sample_to_s16_le(0.0), [0x00, 0x00]);
        assert_eq!(pcm_sample_to_s16_le(1.0), [0xFF, 0x7F]);
        assert_eq!(pcm_sample_to_s16_le(-1.0), [0x01, 0x80]);
        assert_eq!(pcm_sample_to_s16_le(0.5), [0x00, 0x40]);
        assert_eq!(pcm_sample_to_s16_le(-0.5), [0x00, 0xC0]);
        assert_eq!(pcm_sample_to_s16_le(2.0), [0xFF, 0x7F], "clamped high");
        assert_eq!(pcm_sample_to_s16_le(-2.0), [0x01, 0x80], "clamped low");
    }

    /// Vorbis (a codec the *audio* pipeline handles but the remux
    /// decodes rather than passes through) maps to the decode plan,
    /// not an error — the guard only rejects what neither path can
    /// carry.
    #[test]
    fn vorbis_maps_to_the_decode_plan() {
        let input = MediaInput::open(&fixture_path("vorbis+vp8.webm"))
            .expect("the vorbis+vp8 fixture must open");
        let track = input.audio_track().expect("the fixture has audio");
        assert!(
            matches!(audio_plan_for(&track), Ok(AudioPlan::Vorbis)),
            "Vorbis maps to the LPCM decode plan"
        );
        // And Opus maps to passthrough with the parsed OpusHead.
        let input = MediaInput::open(&fixture_path("opus+vp9.webm"))
            .expect("the opus+vp9 fixture must open");
        let track = input.audio_track().expect("the fixture has audio");
        match audio_plan_for(&track) {
            Ok(AudioPlan::Opus { head, .. }) => {
                assert_eq!(head.pre_skip, 312);
                assert_eq!(head.channel_count, 2);
            }
            other => panic!("expected the Opus passthrough plan, got: {other:?}"),
        }
    }
}
