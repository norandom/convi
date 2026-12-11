# Fixture Sources

Provenance of the four committed sample WebM files in this directory
(task 1.5; requirements.md §1.1, §2.1, §3.1; design.md, File Structure Plan /
Testing Strategy).

All files are **complete, unmodified downloads over HTTPS** from official,
freely-licensed sample media sources. None were cut, trimmed, or re-muxed
(sizes were kept small by choosing short samples), and none were produced by
or derived from ffmpeg in this project (Req 6.4 applies to the converter's
toolchain; the files themselves come from official media archives as the
task directs).

| fixture | codecs | size | duration | source | license |
|---|---|---|---|---|---|
| `opus+vp9.webm` | VP9 video (160x240) + Opus audio (48 kHz stereo) | 86,473 B | 15.09 s | Wikimedia Commons | Public domain |
| `vorbis+vp8.webm` | VP8 video (720x1080) + Vorbis audio (44.1 kHz stereo) | 1,632,033 B | 15.07 s | Wikimedia Commons | Public domain |
| `opus-only.webm` | Opus audio only (48 kHz stereo) | 107,315 B | 11.14 s | Wikimedia Commons | CC BY 4.0 |
| `vp9-only.webm` | VP9 video only (1280x720) | 1,046,354 B | 10.00 s | test-videos.co.uk | CC BY 3.0 |

Every file was verified after download with `file(1)` (all report `WebM`)
and with `tests/fixtures_probe.rs`, which opens each file with symphonia's
Matroska/WebM format reader and asserts the exact stream combination
(track count, media type, codec) plus usable track parameters (sample rate,
channels, pixel dimensions). The probe's observed values are recorded below
per fixture.

---

## `opus+vp9.webm` — VP9 + Opus

* **Source**: Wikimedia Commons transcode of
  [File:Urmia lake drought.webm](https://commons.wikimedia.org/wiki/File:Urmia_lake_drought.webm)
  (240p VP9 transcode):
  <https://upload.wikimedia.org/wikipedia/commons/transcoded/a/a4/Urmia_lake_drought.webm/Urmia_lake_drought.webm.240p.vp9.webm>
* **Content**: "Urmia lake drought" — NASA satellite imagery animation of
  Lake Urmia, Iran (uploaded to Commons as "own work using NASA pictures").
* **License**: Public domain
  (NASA imagery; see the
  [file page](https://commons.wikimedia.org/wiki/File:Urmia_lake_drought.webm)
  on Wikimedia Commons).
* **Codecs** (symphonia probe): 1 video track VP9 160x240 +
  1 audio track Opus, 48,000 Hz, 2 channels. Media duration 15.09 s.
* **Why this file**: Wikimedia's VP9 transcodes pair VP9 with Opus audio —
  the primary codec combination of browser-recorded WebM (the converter's
  target input, design.md Architecture). Short, tiny, and public domain.

## `vorbis+vp8.webm` — VP8 + Vorbis

* **Source**: Wikimedia Commons original file
  [File:Urmia lake drought.webm](https://commons.wikimedia.org/wiki/File:Urmia_lake_drought.webm):
  <https://upload.wikimedia.org/wikipedia/commons/a/a4/Urmia_lake_drought.webm>
* **Content**: same NASA satellite imagery animation as above, in the
  originally uploaded encoding.
* **License**: Public domain (as above).
* **Codecs** (symphonia probe): 1 video track VP8 720x1080 +
  1 audio track Vorbis, 44,100 Hz, 2 channels. Media duration 15.07 s.
* **Why this file**: the VP8+Vorbis pairing is the classic WebM
  combination (the WebM 1.0 profile). Using the original upload of the
  same source video as the VP9 fixture keeps the fixture set uniform:
  both video+audio fixtures show the same content in the two WebM codec
  generations, so conversion behaviour can be compared between them.
* **Note**: the task suggested `video.webmfiles.org` (Big Buck Bunny
  trailer, VP8+Vorbis) for this slot, but that host no longer resolves
  (DNS failure at download time), so the Commons file was used instead.

## `opus-only.webm` — Opus audio only

* **Source**: Wikimedia Commons
  [File:Northern Bush Katydid (Scudderia septentrionalis) chirping.webm](https://commons.wikimedia.org/wiki/File:Northern_Bush_Katydid_(Scudderia_septentrionalis)_chirping.webm):
  <https://upload.wikimedia.org/wikipedia/commons/3/3b/Northern_Bush_Katydid_%28Scudderia_septentrionalis%29_chirping.webm>
* **Content**: field recording of a northern bush katydid chirping, by
  Commons user Tlee6552 ("own work").
* **License**: CC BY 4.0
  (<https://creativecommons.org/licenses/by/4.0>) — attribution required:
  "Tlee6552, CC BY 4.0, via Wikimedia Commons".
* **Codecs** (symphonia probe): 1 audio track Opus, 48,000 Hz,
  2 channels; no video track. Media duration 11.14 s.
* **Why this file**: an audio-only WebM input exercises the MP3 pipeline
  without video and the MP4 no-video failure path (§2.2, §3.3). An
  Opus-in-WebM recording was preferred over Ogg/Opus samples (e.g. from
  xiph.org, which hosts Opus in Ogg only) because the container must be
  WebM.

## `vp9-only.webm` — VP9 video only

* **Source**: test-videos.co.uk Big Buck Bunny 10-second VP9 clip
  ([Big Buck Bunny — WEBM (VP9)](https://test-videos.co.uk/bigbuckbunny/webm-vp9),
  file `Big_Buck_Bunny_720_10s_1MB.webm`, credited on that page to
  <https://peach.blender.org/>):
  <https://test-videos.co.uk/vids/bigbuckbunny/webm/vp9/720/Big_Buck_Bunny_720_10s_1MB.webm>
* **Content**: 10 seconds (1920x1080 clip, 1280x720 variant) of the open
  movie *Big Buck Bunny* by the Blender Foundation.
* **License**: CC BY 3.0
  (<https://creativecommons.org/licenses/by/3.0/>) — © Blender Foundation,
  peach.blender.org. test-videos.co.uk distributes the clips for testing
  and links the CC BY 3.0 license from its site.
* **Codecs** (symphonia probe): 1 video track VP9 1280x720; no audio
  track (the test-videos.co.uk clips are silent). Media duration 10.00 s.
* **Why this file**: a video-only WebM input exercises the MP4 pipeline
  without audio and the MP3 no-audio failure path (§2.2, §3.3). No audio
  track is exactly what this fixture needs, so a silent clip is a feature,
  not a compromise.

---

## Reproducibility

Download the four files again (the two Urmia files and the katydid are
served by Wikimedia; the Big Buck Bunny clip by test-videos.co.uk):

```sh
curl -o opus+vp9.webm   'https://upload.wikimedia.org/wikipedia/commons/transcoded/a/a4/Urmia_lake_drought.webm/Urmia_lake_drought.webm.240p.vp9.webm'
curl -o vorbis+vp8.webm 'https://upload.wikimedia.org/wikipedia/commons/a/a4/Urmia_lake_drought.webm'
curl -o opus-only.webm  'https://upload.wikimedia.org/wikipedia/commons/3/3b/Northern_Bush_Katydid_%28Scudderia_septentrionalis%29_chirping.webm'
curl -o vp9-only.webm   'https://test-videos.co.uk/vids/bigbuckbunny/webm/vp9/720/Big_Buck_Bunny_720_10s_1MB.webm'
```

Each download's integrity is guarded by `tests/fixtures_probe.rs`: the
suite fails if any file is missing, is not opened by symphonia's
Matroska/WebM reader, or does not expose exactly the stream combination
documented above.
