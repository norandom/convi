# Requirements Document

## Introduction
The converter is a command-line tool for people who need to turn WebM recordings (browser captures, screen recordings) into MP3 audio or MP4 video files. Today this requires installing and scripting external media CLI tools (ffmpeg, gst-transcoder-1.0, gst-launch-1.0); the converter replaces that with one self-contained executable that can be shipped, embedded, and run anywhere. The start subset is deliberately small: WebM input, MP3 and MP4 output only. Per project constraints, the implementation language is Rust, the deliverable is a single self-contained binary per platform (Linux, macOS, Windows), and builds are produced locally via a Dagger CI pipeline.

## Boundary Context (Optional)
- **In scope**: converting a local WebM file to MP3 (audio) and to MP4 (video, preserving audio when present); a minimal CLI (input path, output path, help); clear errors and exit codes; single-file self-contained executables for Linux, macOS, and Windows; local Dagger CI builds.
- **Out of scope**: any input format other than WebM; any output format other than MP3/MP4; batch conversion, watch mode, or directory input; GUI; network/streaming input; editing operations (trim, crop, filters); subtitles; hardware acceleration; plugin architecture; any use of ffmpeg, libav* components (libavcodec/libavformat/libswscale/...), GStreamer, or any other C media framework — whether as a runtime dependency, statically linked, vendored, or embedded in the binary.
- **Adjacent expectations**: the converter depends only on the operating system and its own binary at runtime (no separately installed media framework or CLI tool, and no media components compiled into the binary); the implementation is pure Rust only; the Dagger engine is available locally for running the CI build pipeline.

## Requirements

### Requirement 1: WebM input handling
**Objective:** As a user with a WebM recording, I want the converter to accept a local WebM file, so that I can transcode it without any pre-processing step.

#### Acceptance Criteria
1. When the user provides a path to a valid WebM file, the converter shall read the file and identify its audio and video streams.
2. If the input file does not exist or is not readable, then the converter shall print an error message to stderr and exit with a non-zero status code.
3. If the input file is not a valid WebM container, then the converter shall print an error message describing the problem to stderr and exit with a non-zero status code.

### Requirement 2: WebM to MP3 conversion
**Objective:** As a user, I want to convert a WebM file to an MP3 audio file, so that I can extract the audio or play it in audio-only players.

#### Acceptance Criteria
1. When the user requests an MP3 output path for a WebM input that contains an audio stream, the converter shall produce an MP3 file containing that audio track.
2. When the WebM input contains no audio stream and an MP3 output is requested, then the converter shall print an error message to stderr, create no output file, and exit with a non-zero status code.
3. The converter shall write the MP3 output to the exact path given by the user, creating the file or overwriting an existing one.

### Requirement 3: WebM to MP4 conversion
**Objective:** As a user, I want to convert a WebM file to an MP4 video file, so that I can play or share the recording on players that do not support WebM.

#### Acceptance Criteria
1. When the user requests an MP4 output path for a WebM input that contains a video stream, the converter shall produce a valid MP4 file containing the video stream.
2. When the WebM input contains both video and audio streams and an MP4 output is requested, the converter shall preserve both streams in the MP4 output.
3. If the WebM input contains no video stream and an MP4 output is requested, then the converter shall print an error message to stderr, create no output file, and exit with a non-zero status code.

### Requirement 4: Command-line interface
**Objective:** As a user, I want a simple, predictable command-line interface, so that I can convert files with one command and discover usage on my own.

#### Acceptance Criteria
1. The converter shall accept the input file path and output file path as command-line arguments.
2. The converter shall infer the target format from the output file extension (`.mp3` or `.mp4`).
3. If the output file extension is neither `.mp3` nor `.mp4`, then the converter shall print a usage error to stderr and exit with a non-zero status code without reading the input.
4. Where the converter is invoked with a help flag, it shall print usage information describing arguments and supported formats and exit with status code zero.
5. Where the converter is invoked without the required arguments, it shall print a usage error to stderr and exit with a non-zero status code.

### Requirement 5: Errors, diagnostics, and exit status
**Objective:** As a user or script author, I want failures to be reported clearly and consistently, so that I can tell success from failure and debug problems in automation.

#### Acceptance Criteria
1. If any stage of the conversion fails (unsupported codec in the input, decode error, or output write failure), then the converter shall print a diagnostic message to stderr and exit with a non-zero status code.
2. If a conversion fails after the output file was partially written, then the converter shall remove the partial output file before exiting.
3. When the converter completes a conversion successfully, it shall exit with status code zero.
4. When an error occurs, the converter shall not print diagnostics to stdout, so that stdout stays clean for scripting.

### Requirement 6: Self-contained cross-platform distribution
**Objective:** As a developer shipping the tool to others, I want one self-contained executable per platform, so that end users need no additional media software installed.

#### Acceptance Criteria
1. The converter shall be distributable as a single self-contained executable file per platform, which runs without any separately installed media framework, codec pack, or external CLI tool at runtime.
2. The converter shall run on Linux (x86_64), macOS (Apple Silicon and Intel), and Windows (x86_64).
3. The converter binaries for all supported platforms shall be buildable by running the project's CI pipeline locally on a developer machine.
4. The converter shall not contain, link, or invoke ffmpeg, libav* components, GStreamer, or any other external media-processing component, whether dynamically linked, statically linked, vendored, or embedded in the binary.

### Requirement 7: Multi-directional conversion matrix
**Objective:** As a user with media in more than one container, I want to convert between the common containers in one tool, so that I do not need a different utility per direction.

#### Acceptance Criteria
1. The converter shall accept WebM/Matroska, MP4 and MP3 inputs, detected from the file's content (not its extension), and shall refuse an unrecognized input with a clear diagnostic.
2. The converter shall support the conversion matrix: WebM→MP3, WebM→MP4, WebM→Ogg, WebM→MKV, MP4→MP3, MP4→MKV, MP4→Ogg and MP3→Ogg.
3. The converter shall refuse a matrix cell it does not support (a same-format conversion, or an audio-only input asked for a video container) with a diagnostic naming why, after the input is opened, without writing an output file.
4. The Ogg output shall be Vorbis-encoded from the decoded audio at the source's sample rate (~160 kbps VBR, `-q5`), and the MKV output shall pass video and audio samples through without decoding them.
5. Every new pipeline shall obey Requirement 6.4: pure-Rust libraries only (rusty_vorbis, ogg, broadcast-matroska), verified by the dependency audit.
