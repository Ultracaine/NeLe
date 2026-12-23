use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub type TrackId = u64;
pub type ClipId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    pub kind: TrackKind,
    pub clips: Vec<Clip>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub source: PathBuf,
    /// Position on the timeline, in seconds.
    pub start: f64,
    /// Position in the source file, in seconds.
    pub source_in: f64,
    pub duration: f64,
    pub fade_in: f64,
    pub fade_out: f64,
    /// Overlap with the preceding clip for a dissolve.
    pub dissolve_in: f64,
    /// Overlap with the following clip for a dissolve.
    pub dissolve_out: f64,
}

impl Clip {
    pub fn end(&self) -> f64 {
        self.start + self.duration
    }

    pub fn contains(&self, time: f64) -> bool {
        time >= self.start && time < self.end()
    }

    pub fn source_time_at(&self, time: f64) -> f64 {
        self.source_in + (time - self.start).clamp(0.0, self.duration)
    }

    /// Opacity used by the preview compositor. Fade and dissolve durations
    /// are allowed to overlap; the smallest resulting factor wins.
    pub fn opacity_at(&self, time: f64) -> f32 {
        if !self.contains(time) {
            return 0.0;
        }

        let local = time - self.start;
        let remaining = self.end() - time;
        let mut opacity = 1.0_f64;

        for (elapsed, duration) in [
            (local, self.fade_in),
            (local, self.dissolve_in),
            (remaining, self.fade_out),
            (remaining, self.dissolve_out),
        ] {
            if duration > 0.0 && elapsed < duration {
                opacity = opacity.min((elapsed / duration).max(0.0));
            }
        }

        opacity.clamp(0.0, 1.0) as f32
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub tracks: Vec<Track>,
    pub playhead: f64,
    next_track_id: TrackId,
    next_clip_id: ClipId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewClip {
    pub clip_id: ClipId,
    pub source: PathBuf,
    pub source_time: f64,
    pub opacity: f32,
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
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
            playhead: 0.0,
            next_track_id: 3,
            next_clip_id: 1,
        }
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
        start: f64,
        source_in: f64,
        duration: f64,
    ) -> Result<ClipId> {
        validate_time(start, "timeline start")?;
        validate_time(source_in, "source in")?;
        if !duration.is_finite() || duration <= 0.0 {
            bail!("clip duration must be greater than zero");
        }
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
            duration,
            fade_in: 0.0,
            fade_out: 0.0,
            dissolve_in: 0.0,
            dissolve_out: 0.0,
        });
        track.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(id)
    }

    pub fn add_media(
        &mut self,
        kind: TrackKind,
        source: PathBuf,
        start: f64,
        source_in: f64,
        duration: f64,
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

    pub fn move_clip(&mut self, clip_id: ClipId, new_start: f64) -> Result<()> {
        validate_time(new_start, "timeline start")?;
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
        new_start: f64,
    ) -> Result<()> {
        validate_time(new_start, "timeline start")?;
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

    pub fn split_clip(&mut self, clip_id: ClipId, at: f64) -> Result<ClipId> {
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
        let left_duration = at - original.start;
        let right_duration = original.end() - at;
        if left_duration <= 0.0 || right_duration <= 0.0 {
            bail!("split point must be inside the clip");
        }

        let new_id = self.next_clip_id;
        self.next_clip_id += 1;
        let mut right = original.clone();
        right.id = new_id;
        right.start = at;
        right.source_in = original.source_in + left_duration;
        right.duration = right_duration;
        right.fade_in = 0.0;
        right.dissolve_in = 0.0;

        let track = self
            .tracks
            .iter_mut()
            .find(|track| track.id == track_id)
            .expect("track location is valid");
        track.clips[index].duration = left_duration;
        track.clips[index].fade_out = 0.0;
        track.clips[index].dissolve_out = 0.0;
        track.clips.push(right);
        track.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(new_id)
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

    pub fn set_fade(&mut self, clip_id: ClipId, fade_in: f64, fade_out: f64) -> Result<()> {
        validate_time(fade_in, "fade in")?;
        validate_time(fade_out, "fade out")?;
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
    pub fn set_dissolve_in(&mut self, clip_id: ClipId, duration: f64) -> Result<()> {
        validate_time(duration, "dissolve")?;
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
        if duration == 0.0 {
            self.clip_mut(clip_id)
                .expect("clip location is valid")
                .dissolve_in = 0.0;
            return Ok(());
        }

        let previous = self.tracks[track_index]
            .clips
            .iter()
            .filter(|other| other.id != clip_id && other.start < clip.start)
            .max_by(|a, b| a.start.total_cmp(&b.start))
            .cloned();
        let (new_start, dissolve) = if let Some(previous) = &previous {
            let desired_start = if clip.start >= previous.end() {
                (previous.end() - duration).max(previous.start)
            } else {
                clip.start
            };
            let overlap = (previous.end() - desired_start)
                .max(0.0)
                .min(duration)
                .min(previous.duration);
            if overlap <= 0.0 {
                bail!("could not create an overlap with the preceding clip");
            }
            (desired_start, overlap)
        } else {
            (clip.start, duration)
        };

        if (new_start - clip.start).abs() > f64::EPSILON {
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

    pub fn duration(&self) -> f64 {
        self.tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .map(Clip::end)
            .fold(0.0, f64::max)
    }

    pub fn preview_at(&self, time: f64) -> Vec<PreviewClip> {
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
                if clip.contains(time) {
                    let opacity = clip.opacity_at(time);
                    if opacity > 0.0 {
                        result.push(PreviewClip {
                            clip_id: clip.id,
                            source: clip.source.clone(),
                            source_time: clip.source_time_at(time),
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
            track.clips.sort_by(|a, b| a.start.total_cmp(&b.start));
        }
    }
}

fn validate_time(value: f64, name: &str) -> Result<()> {
    if !value.is_finite() || value < 0.0 {
        bail!("{name} must be a finite, non-negative number");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_and_audio_are_independent() {
        let mut project = Project::new("test");
        let video = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 0.0, 0.0, 10.0)
            .unwrap();
        let audio = project
            .add_media(TrackKind::Audio, "music.mp3".into(), 2.0, 0.0, 8.0)
            .unwrap();
        project.move_clip(video, 4.0).unwrap();
        project.move_clip(audio, 1.0).unwrap();
        assert_eq!(project.clip(video).unwrap().start, 4.0);
        assert_eq!(project.clip(audio).unwrap().start, 1.0);
        assert_eq!(project.tracks[0].kind, TrackKind::Video);
        assert_eq!(project.tracks[1].kind, TrackKind::Audio);
    }

    #[test]
    fn split_preserves_source_position() {
        let mut project = Project::new("test");
        let id = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 2.0, 5.0, 10.0)
            .unwrap();
        let right = project.split_clip(id, 7.0).unwrap();
        assert_eq!(project.clip(id).unwrap().duration, 5.0);
        assert_eq!(project.clip(right).unwrap().source_in, 10.0);
        assert_eq!(project.clip(right).unwrap().start, 7.0);
    }

    #[test]
    fn fades_and_dissolves_have_preview_opacity() {
        let mut project = Project::new("test");
        let first = project
            .add_media(TrackKind::Video, "first.mp4".into(), 0.0, 0.0, 5.0)
            .unwrap();
        let second = project
            .add_media(TrackKind::Video, "second.mp4".into(), 4.0, 0.0, 5.0)
            .unwrap();
        project.set_fade(first, 0.0, 1.0).unwrap();
        project.set_dissolve_in(second, 1.0).unwrap();
        assert!(project.clip(first).unwrap().opacity_at(4.5) < 1.0);
        assert!(project.clip(second).unwrap().opacity_at(4.5) < 1.0);
        assert_eq!(project.preview_at(4.5).len(), 2);
    }

    #[test]
    fn moving_between_tracks_preserves_media_type() {
        let mut project = Project::new("test");
        let clip = project
            .add_media(TrackKind::Video, "movie.mp4".into(), 0.0, 0.0, 5.0)
            .unwrap();
        let second_video = project.add_track(TrackKind::Video);
        project.move_clip_to_track(clip, second_video, 3.0).unwrap();
        assert!(project.tracks[0].clips.is_empty());
        assert_eq!(project.tracks[2].clips[0].id, clip);
        assert_eq!(project.clip(clip).unwrap().start, 3.0);

        let audio_track = project.tracks[1].id;
        assert!(project.move_clip_to_track(clip, audio_track, 0.0).is_err());
        assert_eq!(project.clip(clip).unwrap().start, 3.0);
    }

    #[test]
    fn dissolve_closes_a_gap_and_marks_both_edges() {
        let mut project = Project::new("test");
        let first = project
            .add_media(TrackKind::Video, "first.mp4".into(), 0.0, 0.0, 5.0)
            .unwrap();
        let second = project
            .add_media(TrackKind::Video, "second.mp4".into(), 7.0, 0.0, 5.0)
            .unwrap();
        project.set_dissolve_in(second, 1.0).unwrap();
        assert_eq!(project.clip(second).unwrap().start, 4.0);
        assert_eq!(project.clip(second).unwrap().dissolve_in, 1.0);
        assert_eq!(project.clip(first).unwrap().dissolve_out, 1.0);
    }
}
