//! NeLe's editing model and FFmpeg backend.
//!
//! The UI is intentionally kept separate from this crate so the timeline can be
//! tested without a window system.

pub mod ffmpeg;
pub mod timeline;

pub use timeline::{Clip, ClipId, Project, Track, TrackId, TrackKind};
