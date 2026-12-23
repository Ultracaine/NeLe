//! NeLe's editing model and FFmpeg backend.
//!
//! The UI is intentionally kept separate from this crate so the timeline can be
//! tested without a window system.

pub mod editor;
pub mod ffmpeg;
pub mod timeline;

pub use editor::EditorState;
pub use timeline::{
    Clip, ClipId, Frame, FrameRate, Microseconds, Project, Track, TrackId, TrackKind,
    format_timecode, frame_to_microseconds, frame_to_time, time_to_frame,
};
