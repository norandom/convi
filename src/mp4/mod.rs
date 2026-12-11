//! The MP4 output stage of `convi` (design.md, "Components and
//! Interfaces" — Mp4Muxer; requirements.md §3).
//!
//! Task 4.1 delivers the ISO-BMFF box layer in [`boxes`]: pure,
//! data-driven functions that build the file's boxes on `mp4-core`
//! primitives. Task 4.2 will add this module's remux logic —
//! `Mp4Muxer` track management, sample interleaving, and faststart —
//! on top of those box writers; until then this module declares the
//! box layer and nothing else.

/// The box layer (task 4.1). Its builders are dead code in the
/// binary until task 4.2's remux logic consumes them, for the same
/// reason `ConviError` carried a temporary allow in task 1.4: the
/// layer is delivered ahead of its caller. Lift the `allow` in task
/// 4.2.
#[allow(dead_code)]
pub mod boxes;
