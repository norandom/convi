//! Matroska output — the `.mkv` column of the conversion matrix.
//!
//! Like the WebM→MP4 remux (`mp4/mod.rs`), this is a **pass-through
//! remux**: no codec is decoded or re-encoded, every packet's bytes go
//! into the new container unchanged, and only the container's own
//! vocabulary changes — track entries, codec-private shapes, block
//! timestamps and cluster structure. That is why the matrix accepts
//! both Matroska/WebM inputs (codec IDs and CodecPrivate carry over
//! as-is) and MP4 inputs (the mapping below rebuilds what Matroska
//! expects from the MP4 sample-entry data).
//!
//! MP4→Matroska mapping (the only translation work):
//!
//! | MP4                      | Matroska `CodecID`     | `CodecPrivate`            |
//! |--------------------------|------------------------|---------------------------|
//! | `avc1` (H.264)           | `V_MPEG4/ISO/AVC`      | `avcC` as-is              |
//! | `vp09`                   | `V_VP9`                | — (optional)              |
//! | `av01`                   | `V_AV1`                | the `av1C` config OBUs    |
//! | Opus (`dOps`)            | `A_OPUS`               | the `OpusHead`, rebuilt   |
//! | AAC (`esds`)             | `A_AAC`                | the ES descriptor         |
//! | MP3 (`mp4a`)             | `A_MPEG/L3`            | —                         |
//! | LPCM (`sowt`)            | `A_PCM/INT/LIT`        | —                         |
//!
//! Timestamps: symphonia hands every packet its timestamp in the
//! track's time base; the remux converts that to nanoseconds and then
//! to Matroska ticks (TimecodeScale 1 000 000 ns = 1 tick). Keyframes
//! come from the codec's own frame markers, as in the MP4 remux —
//! symphonia exposes no keyframe flag — with one addition: H.264's
//! first NAL unit type (`5` = IDR), read through the length prefix the
//! `avcC` declares.
//!
//! Failures map onto `ConviError`: `UnsupportedCodec` for an input
//! track the table above does not cover, `Mux` for container assembly,
//! `Io` for the writer.

use std::io::{self, Seek, Write};
use std::time::Duration;

use broadcast_matroska::writer::{
    info_element, tracks_element, BlockFlags, InfoSpec, Layout, TrackSpec, Write as MatroskaWrite,
    Writer,
};
use bytes::Bytes;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_PCM_S16LE, CODEC_ID_VORBIS};
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::video::well_known::extra_data::{
    VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG, VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
    VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG,
};
use symphonia::core::codecs::video::CODEC_ID_NULL_VIDEO;
use symphonia::core::codecs::video::well_known::{CODEC_ID_AV1, CODEC_ID_H264, CODEC_ID_VP8, CODEC_ID_VP9};
use symphonia::core::codecs::video::VideoCodecParameters;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::formats::Track;

use crate::error::ConviError;
use crate::input::{Container, MediaInput};
use crate::mp4::{av1_is_keyframe, vp8_is_keyframe, vp9_is_keyframe};
use crate::ui::Ui;

/// The Matroska TimecodeScale: 1 000 000 ns, the standard 1 ms tick —
/// cluster timecodes and block timestamps are expressed in these.
const TIMESTAMPT_SCALE_NS: i64 = 1_000_000;

/// The cluster span: Matroska seeks best with clusters around a few
/// seconds; 5 s is the conventional middle.
const CLUSTER_SPAN: Duration = Duration::from_secs(5);

/// Remux `input` into a Matroska file written to `out`: video and audio
/// tracks pass through, codec private data is translated where the two
/// containers spell it differently, and packets are interleaved in the
/// container's own arrival order.
///
/// The writer needs `Seek`: it patches the `Info.Duration` placeholder
/// (and the SeekHead positions) once the real duration is known, by
/// rewriting bytes at offsets it handed out earlier — the file is
/// complete only after `Writer::finish`'s writes are applied.
pub(crate) fn remux(
    input: &mut MediaInput,
    out: &mut (impl Write + Seek),
    ui: &mut Ui,
) -> Result<(), ConviError> {
    ui.begin_pass("remuxing into Matroska", input.input_len());

    let mut tracks = input.tracks();
    if !tracks.iter().any(is_video) {
        return Err(ConviError::NoVideoStream);
    }
    let container = input.container();

    // Symphonia's ISO-MP4 reader fills a codec id only for sample
    // entries with an `esds`/`avcC`/`hvcC` config atom (AAC, H.264,
    // HEVC); VP8/VP9/AV1 entries come out unnamed — the same
    // documented limitation `tests/mp4.rs` works around at the box
    // level. The first packet of a video track is by definition a
    // keyframe, so its own frame marker names the codec: read packets
    // up to that first video packet (holding everything read), sniff
    // the unnamed video track, then build the track table and write
    // the held packets like any other.
    let mut held: Vec<(usize, symphonia::core::packet::Packet)> = Vec::new();
    let mut classified = false;
    while !classified {
        let Some(packet) = input.next_packet()? else {
            break;
        };
        ui.set_bytes(input.bytes_consumed());
        let Some(position) = tracks
            .iter()
            .position(|track| track.id == packet.track_id)
        else {
            return Err(ConviError::Mux {
                detail: format!(
                    "a packet names track {}, which the container does not carry",
                    packet.track_id
                ),
            });
        };
        if is_video(&tracks[position])
            && video_codec_id(&tracks[position]).is_none()
            && let Some(codec) = sniff_video_codec(packet.data.as_ref())
        {
            name_video_track(&mut tracks[position], codec);
            classified = true;
        }
        held.push((position, packet));
    }

    // One Matroska track entry per demuxed audio or video track, in the
    // container's own track order — indexed by the track ids the
    // packets carry, so tracks out of scope (subtitles, attachments)
    // keep their slots and their packets are skipped.
    let owned: Vec<Option<OwnedSpec>> = tracks
        .iter()
        .map(|track| {
            let in_scope = matches!(
                track.codec_params.as_ref(),
                Some(CodecParameters::Audio(_)) | Some(CodecParameters::Video(_))
            );
            if in_scope {
                owned_spec(track, container).map(Some)
            } else {
                Ok(None)
            }
        })
        .collect::<Result<Vec<Option<_>>, ConviError>>()?;
    let specs: Vec<TrackSpec> = owned
        .iter()
        .flatten()
        .map(|spec| TrackSpec {
            track_number: spec.track_number,
            track_uid: spec.track_uid,
            track_type: spec.track_type,
            codec_id: spec.codec_id.as_str(),
            codec_private: spec.codec_private.as_deref(),
            default_duration_ns: None,
            codec_delay_ns: None,
            seek_pre_roll_ns: None,
            video: spec.video,
            audio: spec.audio,
        })
        .collect();

    let info = info_element(&InfoSpec::new(TIMESTAMPT_SCALE_NS as u64, 0.0))
        .map_err(|error| ConviError::Mux { detail: error.to_string() })?;
    let entries = tracks_element(&specs)
        .map_err(|error| ConviError::Mux { detail: error.to_string() })?;
    let mut writer = Writer::new(
        Layout::new(CLUSTER_SPAN).with_duration_ticks(None),
        &info,
        &entries,
    )
    .map_err(|error| ConviError::Mux { detail: error.to_string() })?;

    let key_tests: Vec<Option<KeyTest>> = tracks.iter().map(|track| key_test(track)).collect();

    // The held packets go in first, in their original arrival order.
    for (position, packet) in held {
        write_block(
            &mut writer,
            &tracks,
            &owned,
            &key_tests,
            position,
            &packet,
            out,
        )?;
    }

    while let Some(packet) = input.next_packet()? {
        ui.set_bytes(input.bytes_consumed());

        // Packets name their track by the container's own track id:
        // Matroska's `TrackNumber` (1-based, and symphonia keeps it) or
        // MP4's track index (0-based). The demuxer's track table is the
        // index either way.
        let Some(position) = tracks
            .iter()
            .position(|track| track.id == packet.track_id)
        else {
            return Err(ConviError::Mux {
                detail: format!(
                    "a packet names track {}, which the container does not carry",
                    packet.track_id
                ),
            });
        };
        write_block(&mut writer, &tracks, &owned, &key_tests, position, &packet, out)?;
    }

    let writes = writer
        .finish()
        .map_err(|error| ConviError::Mux { detail: error.to_string() })?;
    apply(out, writes)?;
    out.flush()?;
    Ok(())
}

/// Write one demuxed packet as a Matroska block — the whole per-packet
/// path the streaming loop and the held packets share.
fn write_block(
    writer: &mut Writer,
    tracks: &[Track],
    owned: &[Option<OwnedSpec>],
    key_tests: &[Option<KeyTest>],
    position: usize,
    packet: &symphonia::core::packet::Packet,
    out: &mut (impl Write + Seek),
) -> Result<(), ConviError> {
    // A track out of scope (subtitle, attachments) keeps its slot but
    // no Matroska entry: its packets are skipped.
    let Some(spec) = owned[position].as_ref() else {
        return Ok(());
    };
    let track = &tracks[position];
    let tick_ns = tick_ns(track)?;
    // A negative first timestamp is legal here: Matroska subtracts a
    // track's codec delay from its packets, so an Opus track's first
    // block can sit below zero (the primary fixture's is −6 ms).
    // The writer clamps the cluster base at zero and carries the
    // negative offset inside the block — exactly how Matroska
    // spells it.
    let timestamp_ticks = tick_ns
        .checked_mul(packet.pts.get())
        .ok_or_else(|| ConviError::Mux {
            detail: "a packet timestamp overflows the Matroska tick scale".to_owned(),
        })? / TIMESTAMPT_SCALE_NS;
    let duration_ticks =
        (tick_ns.saturating_mul(packet.dur.get() as i64) / TIMESTAMPT_SCALE_NS).max(0) as u64;
    let keyframe = key_tests[position]
        .as_ref()
        .map(|test| test(packet.data.as_ref()))
        .unwrap_or(true);
    let writes = writer
        .push_block(
            spec.track_number,
            timestamp_ticks,
            Some(duration_ticks),
            BlockFlags::new(keyframe, false, false),
            Bytes::copy_from_slice(packet.data.as_ref()),
        )
        .map_err(|error| ConviError::Mux { detail: error.to_string() })?;
    apply(out, writes)
}

/// The video track's codec id, when the demuxer filled one. `None` for
/// an unnamed track (symphonia's ISO-MP4 reader leaves VP8/VP9/AV1
/// entries unnamed — see [`sniff_video_codec`]) — including a
/// video-shaped record whose id is still the null one.
fn video_codec_id(track: &Track) -> Option<VideoCodecParameters> {
    match track.codec_params.as_ref()? {
        CodecParameters::Video(params) if params.codec != CODEC_ID_NULL_VIDEO => {
            Some(params.clone())
        }
        _ => None,
    }
}

/// Name an unnamed video track with the sniffed codec id — only the id:
/// the demuxer's own record (geometry, extra data) stays exactly as
/// it read it.
fn name_video_track(track: &mut Track, codec: symphonia::core::codecs::video::VideoCodecId) {
    if let Some(CodecParameters::Video(params)) = track.codec_params.as_mut() {
        params.codec = codec;
    }
}

/// The codec of an unnamed video track, read from the first packet's
/// own frame marker — a keyframe by definition, so its marker names
/// the family: VP9's frame marker, VP8's key-frame bit, or an AV1 OBU
/// sequence header.
fn sniff_video_codec(data: &[u8]) -> Option<symphonia::core::codecs::video::VideoCodecId> {
    if vp9_is_keyframe(data) {
        return Some(CODEC_ID_VP9);
    }
    if vp8_is_keyframe(data) {
        return Some(CODEC_ID_VP8);
    }
    if av1_is_keyframe(data, false) {
        return Some(CODEC_ID_AV1);
    }
    None
}

/// Whether `track` is a video track the demuxer recognized.
fn is_video(track: &Track) -> bool {
    matches!(track.codec_params, Some(CodecParameters::Video(_)))
}

/// The keyframe test of one track: the codec's own frame marker, with
/// `None` for audio (audio blocks are always their own sync points —
/// Matroska only distinguishes keyframes for video). Boxed, because
/// the H.264 and AV1 tests close over the track's configuration.
type KeyTest = Box<dyn Fn(&[u8]) -> bool>;

fn key_test(track: &Track) -> Option<KeyTest> {
    let CodecParameters::Video(params) = track.codec_params.as_ref()? else {
        return None;
    };
    let params = params.clone();
    match params.codec {
        CODEC_ID_VP8 => Some(Box::new(vp8_is_keyframe)),
        CODEC_ID_VP9 => Some(Box::new(vp9_is_keyframe)),
        CODEC_ID_AV1 => Some(Box::new(move |data| {
            av1_is_keyframe(data, av1_reduced_still_picture(&params))
        })),
        CODEC_ID_H264 => Some(Box::new(move |data| h264_is_keyframe(data, &params))),
        _ => None,
    }
}

/// H.264's own keyframe marker: the first NAL unit of an IDR picture is
/// type 5. The NAL length prefix size comes from the track's `avcC`
/// (its fourth byte's low two bits, plus one).
fn h264_is_keyframe(data: &[u8], params: &VideoCodecParameters) -> bool {
    let Some(avc_c) = video_config(params, VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG) else {
        return false;
    };
    let Some(size_byte) = avc_c.get(4) else {
        return false;
    };
    let size = (size_byte & 0x03) as usize + 1;
    if data.len() <= size {
        return false;
    }
    let length = usize::from_be_bytes({
        let mut buffer = [0u8; 8];
        buffer[8 - size..].copy_from_slice(&data[..size]);
        buffer
    });
    let Some(nal) = data.get(size..(size + length).min(data.len())) else {
        return false;
    };
    nal.first().map(|byte| byte & 0x1F == 5).unwrap_or(false)
}

/// AV1's reduced-still-picture-header flag, which shifts the frame
/// marker's meaning — read from the `av1C` when the input carries one,
/// and defaulted off otherwise.
fn av1_reduced_still_picture(params: &VideoCodecParameters) -> bool {
    let Some(av1_c) = video_config(params, VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG) else {
        return false;
    };
    // The av1C: marker|version (2), profile/level (2), then the flags
    // byte whose bit 0x08 is reduced_still_picture_header.
    matches!(av1_c.get(3), Some(byte) if byte & 0x08 != 0)
}

/// The track's decoder configuration bytes for one extra-data id —
/// symphonia's way of carrying a sample entry's codec-specific data
/// (`avcC`, `av1C`, the VP9 profile/level pair, a Matroska
/// CodecPrivate).
fn video_config(
    params: &VideoCodecParameters,
    id: symphonia::core::codecs::video::VideoExtraDataId,
) -> Option<&[u8]> {
    params
        .extra_data
        .iter()
        .find(|extra| extra.id == id)
        .map(|extra| extra.data.as_ref())
}

/// One track's Matroska entry, owned: `TrackSpec` borrows its strings
/// and private data, so the owned form lives until the writer's
/// elements are built.
struct OwnedSpec {
    track_number: u64,
    track_uid: u64,
    track_type: u64,
    codec_id: String,
    codec_private: Option<Vec<u8>>,
    video: Option<(u64, u64)>,
    audio: Option<(u64, f64)>,
}

/// One track's Matroska entry, translated from the demuxed track and
/// the input container.
fn owned_spec(track: &Track, container: Container) -> Result<OwnedSpec, ConviError> {
    let number = track.id as u64 + 1;
    let params = track.codec_params.as_ref().ok_or_else(|| {
        ConviError::UnsupportedCodec {
            codec: "a track the demuxer could not parameterize".to_owned(),
        }
    })?;

    let (codec_id, codec_private, video, audio) = match params {
        CodecParameters::Video(video) => {
            let (id, private) = match (container, video.codec) {
                (_, CODEC_ID_VP8) => ("V_VP8", None),
                (_, CODEC_ID_VP9) => (
                    "V_VP9",
                    video_config(video, VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG)
                        .map(<[u8]>::to_vec),
                ),
                (_, CODEC_ID_AV1) => (
                    "V_AV1",
                    video_config(video, VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG)
                        .map(<[u8]>::to_vec),
                ),
                (_, CODEC_ID_H264) => (
                    "V_MPEG4/ISO/AVC",
                    video_config(video, VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
                        .map(<[u8]>::to_vec),
                ),
                (_, codec) => {
                    return Err(ConviError::UnsupportedCodec {
                        codec: format!("the video codec `{codec}` has no Matroska mapping"),
                    });
                }
            };
            (
                id.to_owned(),
                private,
                Some((
                    video
                        .width
                        .ok_or_else(|| ConviError::UnsupportedCodec {
                            codec: "the video track declares no width".to_owned(),
                        })? as u64,
                    video
                        .height
                        .ok_or_else(|| ConviError::UnsupportedCodec {
                            codec: "the video track declares no height".to_owned(),
                        })? as u64,
                )),
                None,
            )
        }
        CodecParameters::Audio(audio) => {
            let (id, private) = match (container, audio.codec) {
                (_, CODEC_ID_OPUS) => ("A_OPUS", Some(opus_head(container, audio)?)),
                (_, CODEC_ID_VORBIS) => (
                    "A_VORBIS",
                    audio.extra_data.as_deref().map(<[u8]>::to_vec),
                ),
                (Container::Mp4, CODEC_ID_AAC) => (
                    "A_AAC",
                    audio.extra_data.as_deref().map(<[u8]>::to_vec),
                ),
                (Container::Mp4, CODEC_ID_MP3) => ("A_MPEG/L3", None),
                (Container::Mp4, CODEC_ID_PCM_S16LE) => ("A_PCM/INT/LIT", None),
                (_, codec) => {
                    return Err(ConviError::UnsupportedCodec {
                        codec: format!("the audio codec `{codec}` has no Matroska mapping"),
                    });
                }
            };
            (
                id.to_owned(),
                private,
                None,
                Some((
                    audio
                        .channels
                        .as_ref()
                        .map(|channels| channels.count())
                        .ok_or_else(|| ConviError::UnsupportedCodec {
                            codec: "the audio track declares no channels".to_owned(),
                        })? as u64,
                    audio
                        .sample_rate
                        .ok_or_else(|| ConviError::UnsupportedCodec {
                            codec: "the audio track declares no sample rate".to_owned(),
                        })? as f64,
                )),
            )
        }
        CodecParameters::Subtitle(_) => {
            return Err(ConviError::UnsupportedCodec {
                codec: "subtitle tracks are out of scope (design.md \"Out of Boundary\")"
                    .to_owned(),
            });
        }
        _ => {
            return Err(ConviError::UnsupportedCodec {
                codec: "a track with no audio or video parameters".to_owned(),
            });
        }
    };

    Ok(OwnedSpec {
        track_number: number,
        track_uid: number,
        track_type: if is_video(track) { 1 } else { 2 },
        codec_id,
        codec_private,
        video,
        audio,
    })
}

/// The Matroska `CodecPrivate` of an Opus track: the `OpusHead` packet
/// itself. A Matroska input already carries one (it passes through
/// unchanged); an MP4 input stores the same fields in its `dOps` box,
/// which is rebuilt into the packet shape here.
fn opus_head(container: Container, audio: &AudioCodecParameters) -> Result<Vec<u8>, ConviError> {
    match container {
        // The CodecPrivate of a Matroska track *is* the OpusHead.
        Container::Mkv => match audio.extra_data.as_deref() {
            Some(head) => Ok(head.to_vec()),
            None => Err(ConviError::UnsupportedCodec {
                codec: "the Opus track carries no OpusHead".to_owned(),
            }),
        },
        // dOps: version(1) channel count(1) pre-skip(2 LE) input rate(4
        // LE) gain(2 LE) mapping family(1) [mapping table]. OpusHead
        // spells the same fields behind its magic; when dOps's mapping
        // family is non-zero its table carries over byte for byte.
        Container::Mp4 => {
            let d_ops = audio.extra_data.as_deref().ok_or_else(|| {
                ConviError::UnsupportedCodec {
                    codec: "the Opus track carries no dOps".to_owned(),
                }
            })?;
            let mut head = Vec::with_capacity(d_ops.len() + 9);
            head.extend_from_slice(b"OpusHead");
            head.push(1); // OpusHead version 1
            head.extend_from_slice(d_ops);
            Ok(head)
        }
        // A raw-MP3 input never reaches this pipeline (the matrix
        // refuses it before a track is examined), but the function
        // stays total: nothing may fall through to a silent Ok.
        Container::Mp3 => Err(ConviError::UnsupportedCodec {
            codec: "a raw MP3 input cannot carry an Opus track".to_owned(),
        }),
    }
}

/// One time-base tick of `track`, in nanoseconds — the track's
/// rational time base scaled to the nanosecond.
fn tick_ns(track: &Track) -> Result<i64, ConviError> {
    let time_base = track.time_base.ok_or_else(|| ConviError::Mux {
        detail: "the track declares no time base".to_owned(),
    })?;
    let numer = time_base.numer.get() as i64;
    let denom = time_base.denom.get() as i64;
    const NANOS: i64 = 1_000_000_000;
    // ns per tick = numer/denom * 1e9. The exact containers this crate
    // reads — Matroska's nanosecond ticks and MP4's rational
    // timescales — stay exact; anything finer rounds to the
    // nanosecond, below Matroska's own tick resolution anyway.
    if denom >= NANOS {
        Ok(numer * (denom / NANOS).max(1))
    } else {
        Ok((numer as f64 / denom as f64 * NANOS as f64) as i64)
    }
}

/// Apply one batch of the writer's instructions: appends stream, the
/// in-place patches seek to their recorded offset — the two operations
/// the `Info.Duration` and SeekHead patching needs.
fn apply(out: &mut (impl Write + Seek), writes: Vec<MatroskaWrite>) -> Result<(), ConviError> {
    for write in writes {
        match write {
            MatroskaWrite::Append(bytes) => out.write_all(&bytes)?,
            MatroskaWrite::At { offset, bytes } => {
                let current = out.stream_position()?;
                out.seek(io::SeekFrom::Start(offset))?;
                out.write_all(&bytes)?;
                out.seek(io::SeekFrom::Start(current))?;
            }
            _ => {
                return Err(ConviError::Mux {
                    detail: "the Matroska writer emitted an unknown instruction".to_owned(),
                });
            }
        }
    }
    Ok(())
}
