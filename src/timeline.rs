use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

/// A position or duration on the project timeline, expressed in frames.
pub type Frame = u64;
/// A timestamp at the external FFmpeg/CLI boundary.
pub type Microseconds = u64;

pub type TrackId = u64;
pub type ClipId = u64;

/// Rational project frame rate, for example 30/1 or 30000/1001.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameRate {
    pub numerator: u32,
    pub denominator: u32,
}

impl FrameRate {
    pub const DEFAULT: Self = Self {
        numerator: 30,
        denominator: 1,
    };

    pub fn new(numerator: u32, denominator: u32) -> Result<Self> {
        if numerator == 0 || denominator == 0 {
            bail!("frame-rate numerator and denominator must be greater than zero");
        }
        Ok(Self {
            numerator,
            denominator,
        })
    }

    /// Construct a rational rate from a decimal FPS value.
    ///
    /// ffprobe normally supplies an exact rational string, so this method is
    /// primarily useful for user input and tests.
    pub fn from_fps(fps: f64) -> Result<Self> {
        if !fps.is_finite() || fps <= 0.0 {
            bail!("FPS must be a finite number greater than zero");
        }
        if (fps.fract()).abs() < 1e-9 && fps <= u32::MAX as f64 {
            return Self::new(fps.round() as u32, 1);
        }

        // Continued-fraction approximation keeps common rates such as 29.97
        // close to 30000/1001 without storing floating point in the project.
        let mut numerator = 0_u64;
        let mut denominator = 1_u64;
        let mut previous_numerator = 1_u64;
        let mut previous_denominator = 0_u64;
        let mut value = fps;
        for _ in 0..32 {
            let integer = value.floor();
            if integer > u32::MAX as f64 {
                break;
            }
            let a = integer as u64;
            let Some(next_numerator) = a
                .checked_mul(numerator)
                .and_then(|v| v.checked_add(previous_numerator))
            else {
                break;
            };
            let Some(next_denominator) = a
                .checked_mul(denominator)
                .and_then(|v| v.checked_add(previous_denominator))
            else {
                break;
            };
            if next_denominator > 100_000 || next_numerator > u32::MAX as u64 {
                break;
            }
            previous_numerator = numerator;
            previous_denominator = denominator;
            numerator = next_numerator;
            denominator = next_denominator;
            let fraction = value - integer;
            if fraction.abs() < 1e-9 {
                break;
            }
            value = 1.0 / fraction;
        }
        if numerator == 0 || denominator == 0 {
            bail!("could not represent FPS as a rational number");
        }
        Self::new(numerator as u32, denominator as u32)
    }

    pub fn as_f64(self) -> f64 {
        self.numerator as f64 / self.denominator as f64
    }

    /// Number of frame labels in one second for HH:MM:SS:FF display.
    /// Integer rates are exact; fractional rates use the nearest nominal rate.
    pub fn nominal_fps(self) -> u64 {
        let nominal =
            (self.numerator as u64 + self.denominator as u64 / 2) / self.denominator as u64;
        nominal.max(1)
    }

    pub fn time_to_frame(self, time: f64) -> Result<Frame> {
        time_to_frame(time, self)
    }

    pub fn frame_to_time(self, frame: Frame) -> f64 {
        frame_to_time(frame, self)
    }

    pub fn frame_to_microseconds(self, frame: Frame) -> Microseconds {
        frame_to_microseconds(frame, self)
    }

    pub fn timecode(self, frame: Frame) -> String {
        format_timecode(frame, self)
    }
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl FromStr for FrameRate {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim();
        let (numerator, denominator) = value
            .split_once('/')
            .context("frame rate must use numerator/denominator form")?;
        let numerator = numerator
            .parse::<u32>()
            .context("invalid frame-rate numerator")?;
        let denominator = denominator
            .parse::<u32>()
            .context("invalid frame-rate denominator")?;
        Self::new(numerator, denominator)
    }
}

/// Convert seconds to the nearest project frame.
pub fn time_to_frame(time: f64, fps: FrameRate) -> Result<Frame> {
    if !time.is_finite() || time < 0.0 {
        bail!("time must be a finite, non-negative number");
    }
    let frames = time * fps.numerator as f64 / fps.denominator as f64;
    if frames > Frame::MAX as f64 {
        bail!("time is too large for the frame timeline");
    }
    Ok(frames.round() as Frame)
}

/// Convert a frame to seconds. This is intended for FFmpeg and other APIs
/// which do not accept integer frame coordinates directly.
pub fn frame_to_time(frame: Frame, fps: FrameRate) -> f64 {
    frame as f64 * fps.denominator as f64 / fps.numerator as f64
}

/// Convert a frame to a rounded microsecond timestamp using integer arithmetic.
pub fn frame_to_microseconds(frame: Frame, fps: FrameRate) -> Microseconds {
    let numerator = frame as u128 * fps.denominator as u128 * 1_000_000_u128;
    let denominator = fps.numerator as u128;
    let microseconds = (numerator + denominator / 2) / denominator;
    u64::try_from(microseconds).unwrap_or(u64::MAX)
}

/// Format a frame as HH:MM:SS:FF. FF is a frame index, not a millisecond part.
pub fn format_timecode(frame: Frame, fps: FrameRate) -> String {
    let nominal_fps = fps.nominal_fps();
    let total_seconds = frame / nominal_fps;
    let frame_in_second = frame % nominal_fps;
    let seconds = total_seconds % 60;
    let total_minutes = total_seconds / 60;
    let minutes = total_minutes % 60;
    let hours = total_minutes / 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}:{frame_in_second:02}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    pub kind: TrackKind,
    pub clips: Vec<Clip>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub source: PathBuf,
    /// Position on the timeline, in project frames.
    pub start: Frame,
    /// Inclusive source position, in project frames.
    pub source_in: Frame,
    /// Exclusive source position, in project frames.
    pub source_out: Frame,
    /// Duration on the timeline, in project frames.
    pub duration: Frame,
    pub fade_in: Frame,
    pub fade_out: Frame,
    /// Overlap with the preceding clip for a dissolve.
    pub dissolve_in: Frame,
    /// Overlap with the following clip for a dissolve.
    pub dissolve_out: Frame,
}

impl Clip {
    pub fn end(&self) -> Frame {
        self.start + self.duration
    }

    pub fn contains(&self, frame: Frame) -> bool {
        frame >= self.start && frame < self.end()
    }

    pub fn source_frame_at(&self, frame: Frame) -> Frame {
        let elapsed = frame.saturating_sub(self.start).min(self.duration);
        self.source_in + elapsed
    }

    /// Opacity used by the preview compositor. Fade and dissolve durations
    /// are allowed to overlap; the smallest resulting factor wins.
    pub fn opacity_at(&self, frame: Frame) -> f32 {
        if !self.contains(frame) {
            return 0.0;
        }

        let local = frame - self.start;
        let remaining = self.end() - frame;
        let mut opacity = 1.0_f64;

        for (elapsed, duration) in [
            (local, self.fade_in),
            (local, self.dissolve_in),
            (remaining, self.fade_out),
            (remaining, self.dissolve_out),
        ] {
            if duration > 0 && elapsed < duration {
                opacity = opacity.min((elapsed as f64 / duration as f64).max(0.0));
            }
        }

        opacity.clamp(0.0, 1.0) as f32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub tracks: Vec<Track>,
    pub playhead: Frame,
    pub fps: FrameRate,
    next_track_id: TrackId,
    next_clip_id: ClipId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewClip {
    pub clip_id: ClipId,
    pub source: PathBuf,
    pub source_time: Frame,
    pub opacity: f32,
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_frame_rate(name, FrameRate::DEFAULT).expect("the default frame rate is valid")
    }

    pub fn with_frame_rate(name: impl Into<String>, fps: FrameRate) -> Result<Self> {
        if fps.numerator == 0 || fps.denominator == 0 {
            bail!("frame-rate numerator and denominator must be greater than zero");
        }
        Ok(Self {
            name: name.into(),
            tracks: vec![
                Track {
                    id: 1,
                    name: "Video 1".into(),
                    kind: TrackKind::Video,
                    clips: Vec::new(),
                },
                Track {
                    id: 2,
                    name: "Audio 1".into(),
                    kind: TrackKind::Audio,
                    clips: Vec::new(),
                },
            ],
            playhead: 0,
            fps,
            next_track_id: 3,
            next_clip_id: 1,
        })
    }

    pub fn add_track(&mut self, kind: TrackKind) -> TrackId {
        let id = self.next_track_id;
        self.next_track_id += 1;
        let number = self
            .tracks
            .iter()
            .filter(|track| track.kind == kind)
            .count()
            + 1;
        let name = match kind {
            TrackKind::Video => format!("Video {number}"),
            TrackKind::Audio => format!("Audio {number}"),
        };
        self.tracks.push(Track {
            id,
            name,
            kind,
            clips: Vec::new(),
        });
        id
    }

    pub fn add_clip(
        &mut self,
        track_id: TrackId,
        source: PathBuf,
        start: Frame,
        source_in: Frame,
        duration: Frame,
    ) -> Result<ClipId> {
        if duration == 0 {
            bail!("clip duration must be greater than zero frames");
        }
        let source_out = source_in
            .checked_add(duration)
            .context("source out point overflow")?;
        let track = self
            .tracks
            .iter_mut()
            .find(|track| track.id == track_id)
            .ok_or_else(|| anyhow::anyhow!("track {track_id} does not exist"))?;
        let id = self.next_clip_id;
        self.next_clip_id += 1;
        track.clips.push(Clip {
            id,
            source,
            start,
            source_in,
            source_out,
            duration,
            fade_in: 0,
            fade_out: 0,
            dissolve_in: 0,
            dissolve_out: 0,
        });
        track
            .clips
            .sort_by(|a, b| a.start.cmp(&b.start).then(a.id.cmp(&b.id)));
        Ok(id)
    }

    pub fn add_media(
        &mut self,
        kind: TrackKind,
        source: PathBuf,
        start: Frame,
        source_in: Frame,
        duration: Frame,
    ) -> Result<ClipId> {
        let existing_track = self
            .tracks
            .iter()
            .find(|track| track.kind == kind)
            .map(|track| track.id);
        let track_id = match existing_track {
            Some(id) => id,
            None => self.add_track(kind),
        };
        self.add_clip(track_id, source, start, source_in, duration)
    }

    pub fn clip_location(&self, clip_id: ClipId) -> Option<(TrackId, usize)> {
        self.tracks.iter().find_map(|track| {
            track
                .clips
                .iter()
                .position(|clip| clip.id == clip_id)
                .map(|index| (track.id, index))
        })
    }

    pub fn clip(&self, clip_id: ClipId) -> Option<&Clip> {
        self.tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .find(|clip| clip.id == clip_id)
    }

    pub fn clip_mut(&mut self, clip_id: ClipId) -> Option<&mut Clip> {
        self.tracks
            .iter_mut()
            .flat_map(|track| track.clips.iter_mut())
            .find(|clip| clip.id == clip_id)
    }

    pub fn move_clip(&mut self, clip_id: ClipId, new_start: Frame) -> Result<()> {
        let clip = self
            .clip_mut(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        clip.start = new_start;
        self.sort_tracks();
        Ok(())
    }

    /// Move a clip between compatible tracks without changing its media type.
    pub fn move_clip_to_track(
        &mut self,
        clip_id: ClipId,
        new_track_id: TrackId,
        new_start: Frame,
    ) -> Result<()> {
        let (old_track_id, index) = self
            .clip_location(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        let kind = self
            .tracks
            .iter()
            .find(|track| track.id == old_track_id)
            .map(|track| track.kind)
            .expect("clip location refers to an existing track");
        let new_track = self
            .tracks
            .iter()
            .find(|track| track.id == new_track_id)
            .ok_or_else(|| anyhow::anyhow!("track {new_track_id} does not exist"))?;
        if new_track.kind != kind {
            bail!("video and audio clips must stay on separate track types");
        }
        if old_track_id == new_track_id {
            return self.move_clip(clip_id, new_start);
        }

        let old_track_index = self
            .tracks
            .iter()
            .position(|track| track.id == old_track_id)
            .expect("clip location refers to an existing track");
        let new_track_index = self
            .tracks
            .iter()
            .position(|track| track.id == new_track_id)
            .expect("new track location was checked above");
        let mut clip = self.tracks[old_track_index].clips.remove(index);
        clip.start = new_start;
        self.tracks[new_track_index].clips.push(clip);
        self.sort_tracks();
        Ok(())
    }

    pub fn split_clip(&mut self, clip_id: ClipId, at: Frame) -> Result<ClipId> {
        let (track_id, index) = self
            .clip_location(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        let original = self
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .and_then(|track| track.clips.get(index))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        if at <= original.start || at >= original.end() {
            bail!("split point must be inside the clip on a frame boundary");
        }
        let left_duration = at - original.start;
        let right_duration = original.end() - at;
        let right_source_in = original.source_in + left_duration;

        let new_id = self.next_clip_id;
        self.next_clip_id += 1;
        let mut right = original.clone();
        right.id = new_id;
        right.start = at;
        right.source_in = right_source_in;
        right.duration = right_duration;
        right.fade_in = 0;
        right.dissolve_in = 0;

        let track = self
            .tracks
            .iter_mut()
            .find(|track| track.id == track_id)
            .expect("track location is valid");
        track.clips[index].duration = left_duration;
        track.clips[index].source_out = right_source_in;
        track.clips[index].fade_out = 0;
        track.clips[index].dissolve_out = 0;
        track.clips.push(right);
        track
            .clips
            .sort_by(|a, b| a.start.cmp(&b.start).then(a.id.cmp(&b.id)));
        Ok(new_id)
    }

    /// Trim the source range of a clip. `in_point` is inclusive and `out_point`
    /// is exclusive; both are project-frame coordinates. The timeline start is
    /// preserved, while duration and source_out are updated together.
    pub fn trim_clip(&mut self, clip_id: ClipId, in_point: Frame, out_point: Frame) -> Result<()> {
        if in_point >= out_point {
            bail!("trim in_point must be smaller than out_point");
        }
        let duration = out_point - in_point;
        let clip = self
            .clip_mut(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        clip.source_in = in_point;
        clip.source_out = out_point;
        clip.duration = duration;
        clip.fade_in = clip.fade_in.min(duration);
        clip.fade_out = clip.fade_out.min(duration);
        clip.dissolve_in = clip.dissolve_in.min(duration);
        clip.dissolve_out = clip.dissolve_out.min(duration);
        Ok(())
    }

    pub fn remove_clip(&mut self, clip_id: ClipId) -> Result<()> {
        let (track_id, index) = self
            .clip_location(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        self.tracks
            .iter_mut()
            .find(|track| track.id == track_id)
            .expect("track location is valid")
            .clips
            .remove(index);
        Ok(())
    }

    pub fn set_fade(&mut self, clip_id: ClipId, fade_in: Frame, fade_out: Frame) -> Result<()> {
        let clip = self
            .clip_mut(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        if fade_in > clip.duration || fade_out > clip.duration {
            bail!("fade cannot be longer than the clip");
        }
        clip.fade_in = fade_in;
        clip.fade_out = fade_out;
        Ok(())
    }

    /// Set a dissolve on the incoming edge of a clip. If there is a gap before
    /// the preceding clip, the clip is moved back just enough to create the
    /// requested overlap. The outgoing edge is set as well for a true crossfade.
    pub fn set_dissolve_in(&mut self, clip_id: ClipId, duration: Frame) -> Result<()> {
        let (track_id, _) = self
            .clip_location(clip_id)
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        let track_index = self
            .tracks
            .iter()
            .position(|track| track.id == track_id)
            .expect("clip location refers to an existing track");
        let clip = self
            .clip(clip_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
        if duration > clip.duration {
            bail!("dissolve cannot be longer than the clip");
        }
        if duration == 0 {
            self.clip_mut(clip_id)
                .expect("clip location is valid")
                .dissolve_in = 0;
            return Ok(());
        }

        let previous = self.tracks[track_index]
            .clips
            .iter()
            .filter(|other| other.id != clip_id && other.start < clip.start)
            .max_by(|a, b| a.start.cmp(&b.start).then(a.id.cmp(&b.id)))
            .cloned();
        let (new_start, dissolve) = if let Some(previous) = &previous {
            let desired_start = if clip.start >= previous.end() {
                previous.end().saturating_sub(duration).max(previous.start)
            } else {
                clip.start
            };
            let overlap = previous
                .end()
                .saturating_sub(desired_start)
                .min(duration)
                .min(previous.duration);
            if overlap == 0 {
                bail!("could not create an overlap with the preceding clip");
            }
            (desired_start, overlap)
        } else {
            (clip.start, duration)
        };

        if new_start != clip.start {
            self.move_clip(clip_id, new_start)?;
        }
        self.clip_mut(clip_id)
            .expect("clip location is valid")
            .dissolve_in = dissolve;
        if let Some(previous_id) = previous.map(|clip| clip.id)
            && let Some(previous) = self.clip_mut(previous_id)
        {
            previous.dissolve_out = dissolve;
        }
        Ok(())
    }

    pub fn duration(&self) -> Frame {
        self.tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(Clip::end)
            .max()
            .unwrap_or(0)
    }

    pub fn duration_seconds(&self) -> f64 {
        frame_to_time(self.duration(), self.fps)
    }

    pub fn preview_at(&self, frame: Frame) -> Vec<PreviewClip> {
        let mut result = Vec::new();
        // Later video tracks are drawn on top, so return them first for the
        // simple preview compositor.
        for track in self
            .tracks
            .iter()
            .rev()
            .filter(|track| track.kind == TrackKind::Video)
        {
            for clip in &track.clips {
                if clip.contains(frame) {
                    let opacity = clip.opacity_at(frame);
                    if opacity > 0.0 {
                        result.push(PreviewClip {
                            clip_id: clip.id,
                            source: clip.source.clone(),
                            source_time: clip.source_frame_at(frame),
                            opacity,
                        });
                    }
                }
            }
        }
        result
    }

    fn sort_tracks(&mut self) {
        for track in &mut self.tracks {
            track
                .clips
                .sort_by(|a, b| a.start.cmp(&b.start).then(a.id.cmp(&b.id)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_frame_rate_converts_time_and_timecode() {
        let fps = FrameRate::new(30, 1).unwrap();
        assert_eq!(time_to_frame(1.5, fps).unwrap(), 45);
        assert_eq!(frame_to_time(45, fps), 1.5);
        assert_eq!(frame_to_microseconds(45, fps), 1_500_000);
        assert_eq!(format_timecode(45, fps), "00:00:01:15");

        let ntsc = FrameRate::new(30000, 1001).unwrap();
        assert_eq!(time_to_frame(1.0, ntsc).unwrap(), 30);
        assert_eq!(frame_to_microseconds(30, ntsc), 1_001_000);
        assert!((frame_to_time(30, ntsc) - 1.001).abs() < 1e-9);
    }

    #[test]
    fn video_and_audio_are_independent() {
        let mut project = Project::new("test");
        let video = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 0, 0, 300)
            .unwrap();
        let audio = project
            .add_media(TrackKind::Audio, "music.mp3".into(), 60, 0, 240)
            .unwrap();
        project.move_clip(video, 120).unwrap();
        project.move_clip(audio, 30).unwrap();
        assert_eq!(project.clip(video).unwrap().start, 120);
        assert_eq!(project.clip(audio).unwrap().start, 30);
        assert_eq!(project.tracks[0].kind, TrackKind::Video);
        assert_eq!(project.tracks[1].kind, TrackKind::Audio);
    }

    #[test]
    fn split_preserves_source_position_on_frame_boundaries() {
        let mut project = Project::new("test");
        let id = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 60, 150, 300)
            .unwrap();
        let right = project.split_clip(id, 210).unwrap();
        assert_eq!(project.clip(id).unwrap().duration, 150);
        assert_eq!(project.clip(id).unwrap().source_out, 300);
        assert_eq!(project.clip(right).unwrap().source_in, 300);
        assert_eq!(project.clip(right).unwrap().source_out, 450);
        assert_eq!(project.clip(right).unwrap().start, 210);
    }

    #[test]
    fn trim_updates_source_range_and_duration() {
        let mut project = Project::new("test");
        let id = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 10, 100, 300)
            .unwrap();
        project.trim_clip(id, 120, 240).unwrap();
        let clip = project.clip(id).unwrap();
        assert_eq!(clip.start, 10);
        assert_eq!(clip.source_in, 120);
        assert_eq!(clip.source_out, 240);
        assert_eq!(clip.duration, 120);
        assert!(project.trim_clip(id, 240, 120).is_err());
    }

    #[test]
    fn fades_and_dissolves_have_preview_opacity() {
        let mut project = Project::new("test");
        let first = project
            .add_media(TrackKind::Video, "first.mp4".into(), 0, 0, 150)
            .unwrap();
        let second = project
            .add_media(TrackKind::Video, "second.mp4".into(), 120, 0, 150)
            .unwrap();
        project.set_fade(first, 0, 30).unwrap();
        project.set_dissolve_in(second, 30).unwrap();
        assert!(project.clip(first).unwrap().opacity_at(135) < 1.0);
        assert!(project.clip(second).unwrap().opacity_at(135) < 1.0);
        assert_eq!(project.preview_at(135).len(), 2);
    }

    #[test]
    fn moving_between_tracks_preserves_media_type() {
        let mut project = Project::new("test");
        let clip = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 0, 0, 150)
            .unwrap();
        let second_video = project.add_track(TrackKind::Video);
        project.move_clip_to_track(clip, second_video, 90).unwrap();
        assert!(project.tracks[0].clips.is_empty());
        assert_eq!(project.tracks[2].clips[0].id, clip);
        assert_eq!(project.clip(clip).unwrap().start, 90);

        let audio_track = project.tracks[1].id;
        assert!(project.move_clip_to_track(clip, audio_track, 0).is_err());
        assert_eq!(project.clip(clip).unwrap().start, 90);
    }

    #[test]
    fn dissolve_closes_a_gap_and_marks_both_edges() {
        let mut project = Project::new("test");
        let first = project
            .add_media(TrackKind::Video, "first.mp4".into(), 0, 0, 150)
            .unwrap();
        let second = project
            .add_media(TrackKind::Video, "second.mp4".into(), 210, 0, 150)
            .unwrap();
        project.set_dissolve_in(second, 30).unwrap();
        assert_eq!(project.clip(second).unwrap().start, 120);
        assert_eq!(project.clip(second).unwrap().dissolve_in, 30);
        assert_eq!(project.clip(first).unwrap().dissolve_out, 30);
    }
}
