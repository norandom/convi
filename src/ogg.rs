//! Ogg Vorbis output — the second audio encode pipeline (matrix column
//! `.ogg`).
//!
//! The shape mirrors `mp3.rs`: PCM in (task 3.1's decode is container-
//! agnostic), one encoder, one drain, one writer. Two deliberate
//! differences from the MP3 path:
//!
//! * **No resampling.** Vorbis takes any rate and channel count, so the
//!   clip encodes at its decoded rate (48 kHz for Opus inputs, 44.1 kHz
//!   for MP3 inputs) — one lossy stage less.
//! * **The quality knob is Vorbis's own `-q` scale.** The simple default
//!   is `-q5` (~160 kbps VBR stereo), the familiar middle of the scale.
//!
//! The encoder hands out packets, not a stream: the first three are the
//! Vorbis identification/comment/setup headers, the rest are audio
//! packets carrying their granule position. The Ogg container layer
//! (RFC 3533 + the Vorbis-in-Ogg mapping) puts each header packet alone
//! on its own page and multiplexes the audio packets, with the EOS flag
//! on the last page — [`ogg::PacketWriter`] owns the paging, the CRC
//! and the lacing.
//!
//! Failures map onto `ConviError` as the module's contract requires:
//! `Encode` for the Vorbis encoder, `Io` for the writer.

use std::io::Write;

use ogg::{PacketWriteEndInfo, PacketWriter};
use rusty_vorbis::{quality01_from_vorbis_q, EncodedPacket, Error as VorbisError, VorbisEncoder, VorbisEncoderConfig};

use crate::audio::PcmBuffer;
use crate::error::ConviError;
use crate::ui::Ui;

/// The simple default quality on Vorbis's `-q` scale (−1..=10): `-q5` is
/// the familiar middle — ~160 kbps VBR stereo, the size a 192 kbps CBR
/// MP3 comes out at, with better quality at the same bitrate.
const QUALITY_Q: f64 = 5.0;

/// The Ogg serial number of the one logical bitstream a convi output
/// carries. Any value is legal; a fixed one keeps outputs byte-stable
/// across runs (deterministic tests, reproducible builds).
const SERIAL: u32 = 0x434F_4E56; // "CONV"

/// Encode `pcm` as Ogg Vorbis into `writer`.
pub(crate) fn encode_ogg(
    pcm: &PcmBuffer,
    writer: &mut impl Write,
    ui: &mut Ui,
) -> Result<(), ConviError> {
    ui.stage("encoding Ogg Vorbis (~160 kbps VBR)");

    let mut encoder = VorbisEncoder::new(VorbisEncoderConfig {
        quality: quality01_from_vorbis_q(QUALITY_Q),
        ..VorbisEncoderConfig::default()
    });

    encoder
        .push_pcm_f32(pcm.samples(), pcm.channels() as u16, pcm.sample_rate())
        .map_err(|error| ConviError::Encode {
            detail: format!("the Vorbis encoder rejected the PCM: {error}"),
        })?;

    // End of input: the encoder flushes its codec delay and the headers,
    // and the packets (headers first, audio behind them) drain through
    // `next_packet` — `Again` means "feed more input" (there is none
    // after `finish`, but the protocol is honored anyway), `Eof` that
    // the stream is fully drained.
    encoder.finish();

    let mut packets = Vec::new();
    loop {
        match encoder.next_packet() {
            Ok(packet) => packets.push(packet),
            Err(VorbisError::Again) => continue,
            Err(VorbisError::Eof) => break,
            Err(other) => {
                return Err(ConviError::Encode {
                    detail: format!("draining the encoded Vorbis failed: {other}"),
                });
            }
        }
    }

    // The Vorbis-in-Ogg mapping: the three headers each end their own
    // page; the audio packets share pages; the last packet of the
    // stream carries EOS. A PCM buffer with no audio (an empty track's
    // decode) leaves the setup header as the last packet, so EOS moves
    // there — an Ogg with headers and no audio is still a well-formed
    // stream.
    let last = packets.len().saturating_sub(1);
    let mut muxer = PacketWriter::new(writer);
    for (index, packet) in packets.into_iter().enumerate() {
        let end = if index == last {
            PacketWriteEndInfo::EndStream
        } else if index < 3 {
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        let granule = granule(&packet);
        muxer
            .write_packet(packet.data, SERIAL, end, granule)
            .map_err(ConviError::Io)?;
        ui.tick();
    }
    Ok(())
}

/// The granule position of one packet: the encoder's own position
/// after the packet (0 for the headers, the sample count for audio),
/// which is exactly what the page containing the packet must carry.
fn granule(packet: &EncodedPacket) -> u64 {
    packet.pts.max(0) as u64
}
