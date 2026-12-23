//! UI-independent state for the scalable frame timeline.
//!
//! The GPUI view owns input handling, while this module owns the values that
//! can be tested without a window: zoom, snapping, ruler ticks and history.

use anyhow::{Context as _, Result, bail};

use crate::timeline::{Clip, ClipId, Frame, Project, TrackId};

pub const MIN_PIXELS_PER_FRAME: f32 = 0.01;
pub const MAX_PIXELS_PER_FRAME: f32 = 80.0;
const DEFAULT_PIXELS_PER_SECOND: f32 = 72.0;
const MAX_HISTORY_ENTRIES: usize = 100;
const MAX_RULER_TICKS: usize = 256;

/// Editor state which is independent from GPUI rendering.
#[derive(Debug, Clone)]
pub struct EditorState {
    project: Project,
    selected: Option<ClipId>,
    pixels_per_frame: f32,
    snap_enabled: bool,
    undo: Vec<Project>,
    redo: Vec<Project>,
}

impl EditorState {
    pub fn new(project: Project) -> Self {
        let pixels_per_frame = (DEFAULT_PIXELS_PER_SECOND / project.fps.as_f64() as f32)
            .clamp(MIN_PIXELS_PER_FRAME, MAX_PIXELS_PER_FRAME);
        Self {
            project,
            selected: None,
            pixels_per_frame,
            snap_enabled: true,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Mutable project access is intended for a single drag transaction.
    /// Call `commit_edit` with the snapshot returned by `begin_edit` when the
    /// gesture ends; discrete operations should use `edit` instead.
    pub fn project_mut(&mut self) -> &mut Project {
        &mut self.project
    }

    pub fn selected(&self) -> Option<ClipId> {
        self.selected
    }

    pub fn select(&mut self, clip_id: Option<ClipId>) {
        self.selected = clip_id.filter(|id| self.project.clip(*id).is_some());
    }

    pub fn playhead(&self) -> Frame {
        self.project.playhead
    }

    pub fn set_playhead(&mut self, frame: Frame) {
        self.project.playhead = frame;
    }

    pub fn pixels_per_frame(&self) -> f32 {
        self.pixels_per_frame
    }

    pub fn set_pixels_per_frame(&mut self, pixels_per_frame: f32) {
        if pixels_per_frame.is_finite() && pixels_per_frame > 0.0 {
            self.pixels_per_frame =
                pixels_per_frame.clamp(MIN_PIXELS_PER_FRAME, MAX_PIXELS_PER_FRAME);
        }
    }

    pub fn zoom_in(&mut self) {
        self.set_pixels_per_frame(self.pixels_per_frame * 1.25);
    }

    pub fn zoom_out(&mut self) {
        self.set_pixels_per_frame(self.pixels_per_frame / 1.25);
    }

    pub fn frame_to_px(&self, frame: Frame) -> f32 {
        frame as f32 * self.pixels_per_frame
    }

    pub fn px_to_frame(&self, pixels: f32) -> Frame {
        if !pixels.is_finite() || pixels <= 0.0 {
            return 0;
        }
        (pixels / self.pixels_per_frame).round() as Frame
    }

    pub fn snap_enabled(&self) -> bool {
        self.snap_enabled
    }

    pub fn set_snap_enabled(&mut self, enabled: bool) {
        self.snap_enabled = enabled;
    }

    pub fn toggle_snap(&mut self) {
        self.snap_enabled = !self.snap_enabled;
    }

    /// Snap to zero, the playhead, or another clip's start/end. The active
    /// clip is excluded so its own edges do not fight the pointer.
    pub fn snap_frame(
        &self,
        requested: Frame,
        threshold_frames: Frame,
        exclude_clip_id: Option<ClipId>,
    ) -> Frame {
        if !self.snap_enabled {
            return requested;
        }
        let mut candidates = vec![0, self.project.playhead];
        for clip in self.project.tracks.iter().flat_map(|track| &track.clips) {
            if exclude_clip_id == Some(clip.id) {
                continue;
            }
            candidates.push(clip.start);
            candidates.push(clip.end());
        }

        let mut best = requested;
        let mut best_distance = u64::MAX;
        for candidate in candidates {
            let distance = requested.abs_diff(candidate);
            if distance <= threshold_frames
                && (distance < best_distance || (distance == best_distance && candidate < best))
            {
                best = candidate;
                best_distance = distance;
            }
        }
        best
    }

    /// Choose a readable time interval whose labels are at least 80 px apart.
    pub fn ruler_step(&self) -> Frame {
        let seconds = [
            0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
            600.0, 1800.0, 3600.0,
        ];
        for seconds in seconds {
            let frames = (seconds * self.project.fps.as_f64()).round().max(1.0) as Frame;
            if frames as f32 * self.pixels_per_frame >= 80.0 {
                return frames;
            }
        }

        // Very small zoom levels need intervals longer than one hour. Keep
        // the calculation in integer frames and avoid an unbounded loop.
        let mut step = 1_u64;
        while (step as f32 * self.pixels_per_frame) < 80.0 {
            let Some(next) = step.checked_mul(10) else {
                break;
            };
            step = next;
        }
        step
    }

    /// Return at most 256 ruler ticks, increasing the step for long timelines.
    pub fn ruler_frames(&self, end: Frame) -> Vec<Frame> {
        let required_step = (end / MAX_RULER_TICKS as Frame).saturating_add(1);
        let step = self.ruler_step().max(required_step).max(1);
        let mut frames = Vec::new();
        let mut frame = 0;
        while frame <= end && frames.len() < MAX_RULER_TICKS {
            frames.push(frame);
            let Some(next) = frame.checked_add(step) else {
                break;
            };
            if next == frame {
                break;
            }
            frame = next;
        }
        frames
    }

    /// Apply a discrete project operation as one undoable transaction.
    pub fn edit<T>(&mut self, operation: impl FnOnce(&mut Project) -> Result<T>) -> Result<T> {
        let before = self.project.clone();
        let mut next = before.clone();
        let value = operation(&mut next)?;
        if next != before {
            self.push_undo(before);
            self.redo.clear();
            self.project = next;
        }
        Ok(value)
    }

    pub fn begin_edit(&self) -> Project {
        self.project.clone()
    }

    /// Commit a drag or other multi-step mutation as one history entry.
    pub fn commit_edit(&mut self, before: Project) -> bool {
        if before == self.project {
            return false;
        }
        self.push_undo(before);
        self.redo.clear();
        true
    }

    pub fn cancel_edit(&mut self, before: Project) {
        self.project = before;
        self.selected = self.selected.filter(|id| self.project.clip(*id).is_some());
    }

    fn push_undo(&mut self, before: Project) {
        self.undo.push(before);
        if self.undo.len() > MAX_HISTORY_ENTRIES {
            self.undo.remove(0);
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.project.clone());
        self.project = previous;
        self.selected = self.selected.filter(|id| self.project.clip(*id).is_some());
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.project.clone());
        self.project = next;
        self.selected = self.selected.filter(|id| self.project.clip(*id).is_some());
        true
    }

    /// Trim the left edge while preserving the right edge and source_out.
    /// Extending left is limited by the available source frames before
    /// source_in; shortening is limited to one frame.
    pub fn trim_clip_start(&mut self, clip_id: ClipId, new_start: Frame) -> Result<()> {
        self.edit(|project| trim_clip_start_in_place(project, clip_id, new_start))
    }

    /// Trim the right edge while preserving the left edge and source_in.
    pub fn trim_clip_end(&mut self, clip_id: ClipId, new_end: Frame) -> Result<()> {
        self.edit(|project| trim_clip_end_in_place(project, clip_id, new_end))
    }
}

/// In-place variant used by a drag transaction. It does not create history.
pub fn trim_clip_start_in_place(
    project: &mut Project,
    clip_id: ClipId,
    new_start: Frame,
) -> Result<()> {
    let original = project
        .clip(clip_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
    let end = original
        .start
        .checked_add(original.duration)
        .context("clip end overflow")?;
    if end == 0 {
        bail!("clip must contain at least one frame");
    }
    let minimum_start = original.start.saturating_sub(original.source_in);
    let new_start = new_start.clamp(minimum_start, end - 1);
    let duration = end - new_start;
    let source_in = original
        .source_out
        .checked_sub(duration)
        .context("trimmed source_in would be negative")?;
    let clip = project
        .clip_mut(clip_id)
        .expect("clip location was checked above");
    clip.start = new_start;
    clip.duration = duration;
    clip.source_in = source_in;
    clamp_transitions(clip);
    Ok(())
}

/// In-place variant used by a drag transaction. It does not create history.
pub fn trim_clip_end_in_place(
    project: &mut Project,
    clip_id: ClipId,
    new_end: Frame,
) -> Result<()> {
    let original = project
        .clip(clip_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("clip {clip_id} does not exist"))?;
    let first_end = original.start.checked_add(1).context("clip end overflow")?;
    let new_end = new_end.max(first_end);
    let duration = new_end - original.start;
    let source_out = original
        .source_in
        .checked_add(duration)
        .context("source_out overflow")?;
    let clip = project
        .clip_mut(clip_id)
        .expect("clip location was checked above");
    clip.duration = duration;
    clip.source_out = source_out;
    clamp_transitions(clip);
    Ok(())
}

fn clamp_transitions(clip: &mut Clip) {
    clip.fade_in = clip.fade_in.min(clip.duration);
    clip.fade_out = clip.fade_out.min(clip.duration);
    clip.dissolve_in = clip.dissolve_in.min(clip.duration);
    clip.dissolve_out = clip.dissolve_out.min(clip.duration);
}

/// Move a clip as a discrete undoable operation.
pub fn move_clip_to_track(
    editor: &mut EditorState,
    clip_id: ClipId,
    track_id: TrackId,
    start: Frame,
) -> Result<()> {
    editor.edit(|project| project.move_clip_to_track(clip_id, track_id, start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::{FrameRate, TrackKind};

    fn project_with_clip() -> Project {
        let mut project = Project::with_frame_rate("test", FrameRate::new(30, 1).unwrap()).unwrap();
        project
            .add_media(TrackKind::Video, "movie.mp4".into(), 100, 50, 300)
            .unwrap();
        project
    }

    #[test]
    fn zoom_and_ruler_are_frame_based() {
        let mut editor = EditorState::new(project_with_clip());
        let initial = editor.pixels_per_frame();
        editor.zoom_in();
        assert!(editor.pixels_per_frame() > initial);
        assert_eq!(editor.px_to_frame(editor.frame_to_px(120)), 120);
        let ticks = editor.ruler_frames(10_000);
        assert!(!ticks.is_empty());
        assert!(ticks.len() <= MAX_RULER_TICKS);
        assert!(ticks.windows(2).all(|pair| pair[1] > pair[0]));
    }

    #[test]
    fn snapping_excludes_the_active_clip() {
        let mut project = project_with_clip();
        project
            .add_media(TrackKind::Video, "other.mp4".into(), 500, 0, 100)
            .unwrap();
        project.playhead = 450;
        let mut editor = EditorState::new(project);
        assert_eq!(editor.snap_frame(498, 5, Some(1)), 500);
        assert_eq!(editor.snap_frame(453, 5, Some(1)), 450);
        assert_eq!(editor.snap_frame(102, 5, Some(1)), 102);
        editor.set_snap_enabled(false);
        assert_eq!(editor.snap_frame(498, 5, Some(1)), 498);
    }

    #[test]
    fn left_trim_preserves_right_edge_and_source_out() {
        let mut editor = EditorState::new(project_with_clip());
        editor.trim_clip_start(1, 140).unwrap();
        let clip = editor.project().clip(1).unwrap();
        assert_eq!(clip.start, 140);
        assert_eq!(clip.end(), 400);
        assert_eq!(clip.source_in, 90);
        assert_eq!(clip.source_out, 350);
        assert_eq!(clip.duration, 260);

        editor.trim_clip_start(1, 0).unwrap();
        let clip = editor.project().clip(1).unwrap();
        assert_eq!(clip.start, 50);
        assert_eq!(clip.source_in, 0);
        assert_eq!(clip.source_out, 350);
    }

    #[test]
    fn right_trim_preserves_left_edge_and_source_in() {
        let mut editor = EditorState::new(project_with_clip());
        editor.trim_clip_end(1, 200).unwrap();
        let clip = editor.project().clip(1).unwrap();
        assert_eq!(clip.start, 100);
        assert_eq!(clip.source_in, 50);
        assert_eq!(clip.source_out, 150);
        assert_eq!(clip.duration, 100);
        editor.trim_clip_end(1, 0).unwrap();
        assert_eq!(editor.project().clip(1).unwrap().duration, 1);
    }

    #[test]
    fn drag_transaction_and_undo_redo_are_coalesced() {
        let mut editor = EditorState::new(project_with_clip());
        let before = editor.begin_edit();
        editor.project_mut().move_clip(1, 180).unwrap();
        assert!(editor.commit_edit(before));
        assert!(editor.can_undo());
        assert_eq!(editor.project().clip(1).unwrap().start, 180);
        assert!(editor.undo());
        assert_eq!(editor.project().clip(1).unwrap().start, 100);
        assert!(editor.can_redo());
        assert!(editor.redo());
        assert_eq!(editor.project().clip(1).unwrap().start, 180);
    }
}
