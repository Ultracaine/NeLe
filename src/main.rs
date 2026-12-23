use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gpui::{
    App, AppContext, Application, Bounds, Context, DragMoveEvent, FocusHandle, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, QuitMode, Render,
    SharedString, StatefulInteractiveElement, Styled, TaskExt, Window, WindowBounds, WindowOptions,
    WindowingModes, div, img, px, rgb, size,
};
use gpui_platform_linux::linux_platform;
use nele::{
    editor::{EditorState, trim_clip_end_in_place, trim_clip_start_in_place},
    ffmpeg::{export_project, export_project_with_resolution, probe, render_preview},
    timeline::{
        Clip, ClipId, Frame, Project, Track, TrackId, TrackKind, format_timecode, time_to_frame,
    },
};

const TRACK_LABEL_WIDTH: f32 = 150.0;
const TRACK_HEIGHT: f32 = 64.0;
const RULER_HEIGHT: f32 = 42.0;
const CLIP_HANDLE_WIDTH: f32 = 6.0;

fn one_second(project: &Project) -> Frame {
    time_to_frame(1.0, project.fps).unwrap_or(1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Move,
    TrimStart,
    TrimEnd,
}

#[derive(Clone, Copy)]
struct TimelineDrag {
    clip_id: ClipId,
    kind: TrackKind,
    mode: DragMode,
}

impl Render for TimelineDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.mode {
            DragMode::Move => "Move clip",
            DragMode::TrimStart => "Trim left edge",
            DragMode::TrimEnd => "Trim right edge",
        };
        div()
            .w(px(150.0))
            .h(px(42.0))
            .bg(rgb(0x7c3aed))
            .text_color(rgb(0xffffff))
            .child(format!("{} · clip {}", label, self.clip_id))
    }
}

#[derive(Clone, Copy)]
struct PlayheadDrag;

impl Render for PlayheadDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(100.0))
            .h(px(32.0))
            .bg(rgb(0xef4444))
            .text_color(rgb(0xffffff))
            .child("Playhead")
    }
}

#[derive(Clone, Copy)]
struct PendingDrag {
    clip_id: ClipId,
    mode: DragMode,
    pointer_x: f32,
}

#[derive(Clone)]
struct DragSession {
    before: Project,
    original: Clip,
    origin_pointer_x: f32,
    last_frame: Frame,
    drag: TimelineDrag,
}

struct NeleApp {
    editor: EditorState,
    status: SharedString,
    preview: Option<PathBuf>,
    pending_drag: Option<PendingDrag>,
    drag: Option<DragSession>,
    export_open: bool,
    export_path: String,
    export_width: u32,
    export_height: u32,
    export_focus: Option<FocusHandle>,
    root_focus: Option<FocusHandle>,
}

impl NeleApp {
    fn new(paths: &[PathBuf]) -> Self {
        let mut project = Project::new("NeLe project");
        let mut messages = Vec::new();
        for path in paths {
            match add_media_to_project(&mut project, path) {
                Ok(()) => messages.push(path.display().to_string()),
                Err(error) => messages.push(format!("{}: {error}", path.display())),
            }
        }
        let status = if messages.is_empty() {
            "Pass media files as arguments, then drag clips on the timeline".into()
        } else {
            format!("Loaded: {}", messages.join(", ")).into()
        };
        Self {
            editor: EditorState::new(project),
            status,
            preview: None,
            pending_drag: None,
            drag: None,
            export_open: false,
            export_path: PathBuf::from("NeLe-export.mp4").display().to_string(),
            export_width: 1280,
            export_height: 720,
            export_focus: None,
            root_focus: None,
        }
    }

    fn selected_clip(&self) -> Option<Clip> {
        self.editor
            .selected()
            .and_then(|id| self.editor.project().clip(id).cloned())
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let output = std::env::temp_dir().join("nele-preview.png");
        let frame = self.editor.playhead();
        match render_preview(self.editor.project(), frame, &output) {
            Ok(()) => {
                self.preview = Some(output);
                self.status = format!(
                    "Preview updated at {}",
                    format_timecode(frame, self.editor.project().fps)
                )
                .into();
            }
            Err(error) => self.status = format!("Preview: {error}").into(),
        }
        cx.notify();
    }

    fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_drag = None;
        if let Some(session) = self.drag.take() {
            self.editor.cancel_edit(session.before);
        }
        self.export_open = true;
        let focus = match &self.export_focus {
            Some(focus) => focus.clone(),
            None => {
                let focus = cx.focus_handle();
                self.export_focus = Some(focus.clone());
                focus
            }
        };
        focus.focus(window, cx);
        self.status = "Choose an output path and resolution".into();
        cx.notify();
    }

    fn close_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_open = false;
        if let Some(focus) = &self.root_focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn export_from_dialog(&mut self, cx: &mut Context<Self>) {
        let output = PathBuf::from(self.export_path.trim());
        if output.as_os_str().is_empty() {
            self.status = "Enter an output path".into();
            cx.notify();
            return;
        }
        match export_project_with_resolution(
            self.editor.project(),
            &output,
            self.export_width,
            self.export_height,
        ) {
            Ok(()) => self.status = format!("Exported {}", output.display()).into(),
            Err(error) => self.status = format!("Export: {error}").into(),
        }
        cx.notify();
    }

    fn export_path_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .export_focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window))
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") {
            self.close_export(window, cx);
        } else if key.eq_ignore_ascii_case("enter") {
            self.export_from_dialog(cx);
        } else if key.eq_ignore_ascii_case("backspace") {
            self.export_path.pop();
            cx.notify();
        } else {
            let modifiers = event.keystroke.modifiers;
            if !modifiers.control
                && !modifiers.alt
                && !modifiers.platform
                && let Some(text) = event.keystroke.key_char.as_deref()
            {
                self.export_path
                    .extend(text.chars().filter(|character| !character.is_control()));
            }
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn split_selected(&mut self, cx: &mut Context<Self>) {
        let result = self
            .selected_clip()
            .ok_or_else(|| anyhow::anyhow!("select a clip first"))
            .and_then(|clip| {
                self.editor
                    .edit(|project| project.split_clip(clip.id, project.playhead).map(|_| ()))
            });
        match result {
            Ok(()) => self.status = "Clip split at playhead".into(),
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn fade_selected(&mut self, incoming: bool, cx: &mut Context<Self>) {
        let Some(clip) = self.selected_clip() else {
            self.status = "Select a clip first".into();
            cx.notify();
            return;
        };
        let one_second = one_second(self.editor.project());
        let (fade_in, fade_out) = if incoming {
            (one_second, clip.fade_out)
        } else {
            (clip.fade_in, one_second)
        };
        let result = self
            .editor
            .edit(|project| project.set_fade(clip.id, fade_in, fade_out));
        match result {
            Ok(()) => {
                self.status = if incoming {
                    "Fade in added".into()
                } else {
                    "Fade out added".into()
                }
            }
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn dissolve_selected(&mut self, cx: &mut Context<Self>) {
        let Some(clip) = self.selected_clip() else {
            self.status = "Select a clip first".into();
            cx.notify();
            return;
        };
        let result = self
            .editor
            .edit(|project| project.set_dissolve_in(clip.id, one_second(project)));
        match result {
            Ok(()) => self.status = "Dissolve added (one-second overlap)".into(),
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(clip_id) = self.editor.selected() else {
            self.status = "Select a clip first".into();
            cx.notify();
            return;
        };
        match self.editor.edit(|project| project.remove_clip(clip_id)) {
            Ok(()) => {
                self.editor.select(None);
                self.status = "Clip removed".into();
            }
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.status = if self.editor.undo() {
            "Undo".into()
        } else {
            "Nothing to undo".into()
        };
        cx.notify();
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        self.status = if self.editor.redo() {
            "Redo".into()
        } else {
            "Nothing to redo".into()
        };
        cx.notify();
    }

    fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.editor.zoom_in();
        cx.notify();
    }

    fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.editor.zoom_out();
        cx.notify();
    }

    fn toggle_snap(&mut self, cx: &mut Context<Self>) {
        self.editor.toggle_snap();
        self.status = if self.editor.snap_enabled() {
            "Snapping enabled".into()
        } else {
            "Snapping disabled".into()
        };
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if self.export_open {
            if self
                .export_focus
                .as_ref()
                .is_some_and(|focus| focus.is_focused(window))
            {
                return;
            }
            if key.eq_ignore_ascii_case("escape") {
                self.close_export(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if key.eq_ignore_ascii_case("escape") {
            if self.drag.is_some() {
                self.cancel_drag(cx);
            }
            cx.stop_propagation();
            return;
        }
        if modifiers.control && key.eq_ignore_ascii_case("z") {
            if modifiers.shift {
                self.redo(cx);
            } else {
                self.undo(cx);
            }
            cx.stop_propagation();
        } else if modifiers.control && key.eq_ignore_ascii_case("y") {
            self.redo(cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("delete") {
            self.delete_selected(cx);
            cx.stop_propagation();
        } else if key == "+" || key == "=" {
            self.zoom_in(cx);
            cx.stop_propagation();
        } else if key == "-" {
            self.zoom_out(cx);
            cx.stop_propagation();
        }
    }

    fn begin_pending_drag(
        &mut self,
        event: &MouseDownEvent,
        clip_id: ClipId,
        mode: DragMode,
        cx: &mut Context<Self>,
    ) {
        self.pending_drag = Some(PendingDrag {
            clip_id,
            mode,
            pointer_x: event.position.x.as_f32(),
        });
        self.editor.select(Some(clip_id));
        cx.notify();
    }

    fn drag_move(
        &mut self,
        event: &DragMoveEvent<TimelineDrag>,
        expected_clip_id: ClipId,
        expected_mode: DragMode,
        cx: &mut Context<Self>,
    ) {
        let drag = *event.drag(cx);
        if drag.clip_id != expected_clip_id || drag.mode != expected_mode {
            return;
        }
        let pointer_x = event.event.position.x.as_f32();
        if self.drag.is_none() {
            let Some(original) = self.editor.project().clip(drag.clip_id).cloned() else {
                return;
            };
            let origin_pointer_x = self
                .pending_drag
                .filter(|pending| pending.clip_id == drag.clip_id && pending.mode == drag.mode)
                .map(|pending| pending.pointer_x)
                .unwrap_or(pointer_x);
            let last_frame = match drag.mode {
                DragMode::Move | DragMode::TrimStart => original.start,
                DragMode::TrimEnd => original.end(),
            };
            self.drag = Some(DragSession {
                before: self.editor.begin_edit(),
                original,
                origin_pointer_x,
                last_frame,
                drag,
            });
        }
        let Some(mut session) = self.drag.clone() else {
            return;
        };
        let pixels_per_frame = self.editor.pixels_per_frame();
        let delta_frames =
            ((pointer_x - session.origin_pointer_x) / pixels_per_frame).round() as i64;
        let requested = match drag.mode {
            DragMode::Move | DragMode::TrimStart => {
                offset_frame(session.original.start, delta_frames)
            }
            DragMode::TrimEnd => offset_frame(session.original.end(), delta_frames),
        };
        let threshold_frames = (8.0 / pixels_per_frame).ceil().max(1.0) as Frame;
        let snapped = self
            .editor
            .snap_frame(requested, threshold_frames, Some(drag.clip_id));
        // Reapply every mouse update to the original snapshot. This prevents
        // clamped transitions from becoming permanently shortened during a drag.
        self.editor.cancel_edit(session.before.clone());
        let result = match drag.mode {
            DragMode::Move => self.editor.project_mut().move_clip(drag.clip_id, snapped),
            DragMode::TrimStart => {
                trim_clip_start_in_place(self.editor.project_mut(), drag.clip_id, snapped)
            }
            DragMode::TrimEnd => {
                trim_clip_end_in_place(self.editor.project_mut(), drag.clip_id, snapped)
            }
        };
        match result {
            Ok(()) => {
                session.last_frame = snapped;
                self.drag = Some(session);
            }
            Err(error) => {
                self.editor.cancel_edit(session.before);
                self.status = format!("Drag: {error}").into();
            }
        }
        cx.notify();
    }

    fn finish_drag(&mut self, target_track: Option<TrackId>, cx: &mut Context<Self>) {
        self.pending_drag = None;
        let Some(session) = self.drag.take() else {
            return;
        };
        let drag = session.drag;
        if drag.mode == DragMode::Move {
            let original_track = session
                .before
                .tracks
                .iter()
                .find(|track| track.clips.iter().any(|clip| clip.id == drag.clip_id))
                .map(|track| track.id);
            let destination = target_track.or(original_track);
            if let Some(destination) = destination {
                let compatible = session
                    .before
                    .tracks
                    .iter()
                    .find(|track| track.id == destination)
                    .is_some_and(|track| track.kind == drag.kind);
                if !compatible {
                    self.editor.cancel_edit(session.before);
                    self.status = "Video and audio clips must stay on separate track types".into();
                    cx.notify();
                    return;
                }
                self.editor.cancel_edit(session.before.clone());
                if let Err(error) = self.editor.project_mut().move_clip_to_track(
                    drag.clip_id,
                    destination,
                    session.last_frame,
                ) {
                    self.editor.cancel_edit(session.before);
                    self.status = format!("Drop: {error}").into();
                    cx.notify();
                    return;
                }
            }
        }
        let changed = self.editor.commit_edit(session.before);
        self.status = if changed {
            match drag.mode {
                DragMode::Move => "Clip moved".into(),
                DragMode::TrimStart => "Left edge trimmed".into(),
                DragMode::TrimEnd => "Right edge trimmed".into(),
            }
        } else {
            "Clip unchanged".into()
        };
        cx.notify();
    }

    fn cancel_drag(&mut self, cx: &mut Context<Self>) {
        self.pending_drag = None;
        if let Some(session) = self.drag.take() {
            self.editor.cancel_edit(session.before);
            self.status = "Edit canceled".into();
        }
        cx.notify();
    }

    fn playhead_move(&mut self, event: &DragMoveEvent<PlayheadDrag>, cx: &mut Context<Self>) {
        let x = event.event.position.x.as_f32() - event.bounds.origin.x.as_f32();
        let frame = self.editor.px_to_frame(x);
        self.editor.set_playhead(frame);
        self.status = format!(
            "Playhead: {}",
            format_timecode(frame, self.editor.project().fps)
        )
        .into();
        cx.notify();
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &Context<Self>,
        action: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> impl IntoElement {
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .bg(rgb(0x374151))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| action(this, window, cx)))
            .child(label)
    }

    fn clip_element(&self, clip: &Clip, kind: TrackKind, cx: &Context<Self>) -> impl IntoElement {
        let clip_id = clip.id;
        let selected = self.editor.selected() == Some(clip_id);
        let color = match (kind, selected) {
            (TrackKind::Video, true) => rgb(0xa78bfa),
            (TrackKind::Video, false) => rgb(0x7c3aed),
            (TrackKind::Audio, true) => rgb(0x34d399),
            (TrackKind::Audio, false) => rgb(0x059669),
        };
        let width = self.editor.frame_to_px(clip.duration).max(18.0);
        let body_width = (width - 2.0 * CLIP_HANDLE_WIDTH).max(1.0);
        let file_name = clip
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let body = div()
            .id(("clip-body", clip_id))
            .absolute()
            .left(px(CLIP_HANDLE_WIDTH))
            .top(px(0.0))
            .w(px(body_width))
            .h_full()
            .cursor_move()
            .text_color(rgb(0xffffff))
            .text_sm()
            .child(file_name)
            .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.begin_pending_drag(event, clip_id, DragMode::Move, cx);
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.pending_drag = None;
                this.editor.select(Some(clip_id));
                this.status = format!("Selected clip {clip_id}").into();
                cx.notify();
            }))
            .on_drag(
                TimelineDrag {
                    clip_id,
                    kind,
                    mode: DragMode::Move,
                },
                |drag, _position, _, cx| cx.new(|_| *drag),
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<TimelineDrag>, _, cx| {
                    this.drag_move(event, clip_id, DragMode::Move, cx);
                }),
            );
        let left_handle = div()
            .id(("trim-start", clip_id))
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w(px(CLIP_HANDLE_WIDTH))
            .h_full()
            .bg(rgb(0xffffff))
            .cursor_ew_resize()
            .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.begin_pending_drag(event, clip_id, DragMode::TrimStart, cx);
                }
            }))
            .on_drag(
                TimelineDrag {
                    clip_id,
                    kind,
                    mode: DragMode::TrimStart,
                },
                |drag, _position, _, cx| cx.new(|_| *drag),
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<TimelineDrag>, _, cx| {
                    this.drag_move(event, clip_id, DragMode::TrimStart, cx);
                }),
            );
        let right_handle = div()
            .id(("trim-end", clip_id))
            .absolute()
            .left(px((width - CLIP_HANDLE_WIDTH).max(CLIP_HANDLE_WIDTH)))
            .top(px(0.0))
            .w(px(CLIP_HANDLE_WIDTH))
            .h_full()
            .bg(rgb(0xffffff))
            .cursor_ew_resize()
            .capture_any_mouse_down(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.begin_pending_drag(event, clip_id, DragMode::TrimEnd, cx);
                }
            }))
            .on_drag(
                TimelineDrag {
                    clip_id,
                    kind,
                    mode: DragMode::TrimEnd,
                },
                |drag, _position, _, cx| cx.new(|_| *drag),
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<TimelineDrag>, _, cx| {
                    this.drag_move(event, clip_id, DragMode::TrimEnd, cx);
                }),
            );
        div()
            .id(("clip", clip_id))
            .absolute()
            .left(px(self.editor.frame_to_px(clip.start)))
            .top(px(8.0))
            .w(px(width))
            .h(px(TRACK_HEIGHT - 16.0))
            .rounded_md()
            .bg(color)
            .border_1()
            .border_color(if selected {
                rgb(0xffffff)
            } else {
                rgb(0x4c1d95)
            })
            .child(body)
            .child(left_handle)
            .child(right_handle)
    }

    fn track_element(
        &self,
        track: &Track,
        content_width: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let track_id = track.id;
        let clips = track
            .clips
            .iter()
            .map(|clip| self.clip_element(clip, track.kind, cx));
        div()
            .id(("track", track_id))
            .relative()
            .w(px(content_width))
            .h(px(TRACK_HEIGHT))
            .border_b_1()
            .border_color(rgb(0x374151))
            .children(clips)
            .on_drop(cx.listener(move |this, drag: &TimelineDrag, _, cx| {
                let target = if drag.mode == DragMode::Move {
                    Some(track_id)
                } else {
                    None
                };
                this.finish_drag(target, cx);
            }))
    }

    fn ruler_element(
        &self,
        content_frames: Frame,
        content_width: f32,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let fps = self.editor.project().fps;
        let ticks = self
            .editor
            .ruler_frames(content_frames)
            .into_iter()
            .map(|frame| {
                div()
                    .absolute()
                    .left(px(self.editor.frame_to_px(frame)))
                    .top(px(0.0))
                    .w(px(1.0))
                    .h_full()
                    .bg(rgb(0x4b5563))
                    .child(
                        div()
                            .absolute()
                            .left(px(4.0))
                            .top(px(4.0))
                            .text_xs()
                            .text_color(rgb(0xd1d5db))
                            .child(format_timecode(frame, fps)),
                    )
            });
        div()
            .id("timeline-ruler")
            .relative()
            .w(px(content_width))
            .h(px(RULER_HEIGHT))
            .bg(rgb(0x1f2937))
            .border_b_1()
            .border_color(rgb(0x4b5563))
            .children(ticks)
            .on_drag(PlayheadDrag, |drag, _position, _, cx| cx.new(|_| *drag))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<PlayheadDrag>, _, cx| {
                    this.playhead_move(event, cx);
                }),
            )
    }

    fn timeline_element(&self, cx: &Context<Self>) -> impl IntoElement {
        let project = self.editor.project();
        let tracks = project.tracks.clone();
        let minimum_frames = one_second(project).saturating_mul(30);
        let content_frames = project
            .duration()
            .saturating_add(minimum_frames)
            .max(minimum_frames);
        let content_width = self.editor.frame_to_px(content_frames).max(320.0);
        let labels = div()
            .w(px(TRACK_LABEL_WIDTH))
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .h(px(RULER_HEIGHT))
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0x4b5563))
                    .child("Tracks"),
            )
            .children(tracks.iter().map(|track| {
                div()
                    .w_full()
                    .h(px(TRACK_HEIGHT))
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0x374151))
                    .child(format!("{} · {}", track.name, track.clips.len()))
            }));
        let ruler = self.ruler_element(content_frames, content_width, cx);
        let track_elements = tracks
            .iter()
            .map(|track| self.track_element(track, content_width, cx));
        let playhead_height = RULER_HEIGHT + TRACK_HEIGHT * tracks.len() as f32;
        let content = div()
            .relative()
            .w(px(content_width))
            .child(ruler)
            .children(track_elements)
            .child(
                div()
                    .absolute()
                    .left(px(self.editor.frame_to_px(self.editor.playhead())))
                    .top(px(0.0))
                    .w(px(2.0))
                    .h(px(playhead_height))
                    .bg(rgb(0xef4444)),
            );
        div().flex().flex_1().min_h_0().child(labels).child(
            div()
                .id("timeline-viewport")
                .flex_1()
                .min_w_0()
                .overflow_x_scroll()
                .overflow_y_scroll()
                .child(content),
        )
    }

    fn export_dialog_element(&self, cx: &Context<Self>) -> impl IntoElement {
        let focus = match &self.export_focus {
            Some(focus) => focus.clone(),
            None => cx.focus_handle(),
        };
        let resolutions = [
            self.toolbar_button("resolution-360", "640×360", cx, |this, _, cx| {
                this.export_width = 640;
                this.export_height = 360;
                cx.notify();
            }),
            self.toolbar_button("resolution-720", "1280×720", cx, |this, _, cx| {
                this.export_width = 1280;
                this.export_height = 720;
                cx.notify();
            }),
            self.toolbar_button("resolution-1080", "1920×1080", cx, |this, _, cx| {
                this.export_width = 1920;
                this.export_height = 1080;
                cx.notify();
            }),
        ];
        div()
            .id("export-dialog")
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_8()
            .bg(rgb(0x111827))
            .text_color(rgb(0xf3f4f6))
            .child(div().text_2xl().child("Export video"))
            .child(div().text_sm().child("Output path"))
            .child(
                div()
                    .id("export-path")
                    .track_focus(&focus)
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x6b7280))
                    .bg(rgb(0x1f2937))
                    .child(self.export_path.clone())
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.export_path_key(event, window, cx);
                    })),
            )
            .child(div().text_sm().child("Resolution"))
            .child(div().flex().gap_2().children(resolutions))
            .child(div().text_sm().child(format!(
                "Current: {}×{}",
                self.export_width, self.export_height
            )))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.toolbar_button(
                        "export-cancel",
                        "Cancel",
                        cx,
                        |this, window, cx| {
                            this.close_export(window, cx);
                        },
                    ))
                    .child(
                        self.toolbar_button("export-confirm", "Export", cx, |this, _, cx| {
                            this.export_from_dialog(cx);
                        }),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child(self.status.clone()),
            )
    }

    fn main_element(&self, cx: &Context<Self>) -> impl IntoElement {
        let project = self.editor.project();
        let mut preview = div()
            .w_full()
            .h(px(220.0))
            .bg(rgb(0x09090b))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0x9ca3af));
        if let Some(path) = self.preview.clone() {
            preview = preview.child(img(path).max_w_full().max_h_full());
        } else {
            preview = preview.child("Preview — press Preview after adding media");
        }
        let toolbar = [
            self.toolbar_button("preview", "Preview", cx, |this, _, cx| {
                this.update_preview(cx);
            }),
            self.toolbar_button("split", "Split", cx, |this, _, cx| {
                this.split_selected(cx);
            }),
            self.toolbar_button("fade-in", "Fade in", cx, |this, _, cx| {
                this.fade_selected(true, cx);
            }),
            self.toolbar_button("fade-out", "Fade out", cx, |this, _, cx| {
                this.fade_selected(false, cx);
            }),
            self.toolbar_button("dissolve", "Dissolve", cx, |this, _, cx| {
                this.dissolve_selected(cx);
            }),
            self.toolbar_button("delete", "Delete", cx, |this, _, cx| {
                this.delete_selected(cx);
            }),
            self.toolbar_button("undo", "Undo", cx, |this, _, cx| {
                this.undo(cx);
            }),
            self.toolbar_button("redo", "Redo", cx, |this, _, cx| {
                this.redo(cx);
            }),
            self.toolbar_button("zoom-out", "Zoom −", cx, |this, _, cx| {
                this.zoom_out(cx);
            }),
            self.toolbar_button("zoom-in", "Zoom +", cx, |this, _, cx| {
                this.zoom_in(cx);
            }),
            self.toolbar_button("snap", "Toggle snapping", cx, |this, _, cx| {
                this.toggle_snap(cx);
            }),
            self.toolbar_button("export", "Export…", cx, |this, window, cx| {
                this.open_export(window, cx);
            }),
        ];
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0x111827))
            .text_color(rgb(0xf3f4f6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_2xl().child("NeLe · frame timeline"))
                    .child(div().text_sm().child(format!(
                        "Playhead: {} · {:.2} px/frame · snapping {}",
                        format_timecode(project.playhead, project.fps),
                        self.editor.pixels_per_frame(),
                        if self.editor.snap_enabled() {
                            "on"
                        } else {
                            "off"
                        }
                    ))),
            )
            .child(div().flex().flex_wrap().gap_2().children(toolbar))
            .child(preview)
            .child(self.timeline_element(cx))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child(self.status.clone()),
            )
    }
}

impl Render for NeleApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root_focus = match &self.root_focus {
            Some(focus) => focus.clone(),
            None => {
                let focus = cx.focus_handle();
                self.root_focus = Some(focus.clone());
                focus.focus(window, cx);
                focus
            }
        };
        let main = self.main_element(cx).into_any_element();
        let dialog = if self.export_open {
            Some(self.export_dialog_element(cx).into_any_element())
        } else {
            None
        };
        div()
            .id("nele-root")
            .size_full()
            .track_focus(&root_focus)
            .child(main)
            .children(dialog)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.key_down(event, window, cx);
            }))
            .on_drop(cx.listener(|this, _drag: &TimelineDrag, _, cx| {
                this.finish_drag(None, cx);
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.cancel_drag(cx);
                }),
            )
    }
}

fn offset_frame(frame: Frame, delta: i64) -> Frame {
    if delta >= 0 {
        frame.saturating_add(delta as u64)
    } else {
        frame.saturating_sub(delta.unsigned_abs())
    }
}

fn add_media_to_project(project: &mut Project, path: &Path) -> Result<()> {
    let info = probe(path)?;
    // The first video stream establishes the project rate. Audio-only projects
    // keep the 30/1 default until a video is loaded.
    if info.has_video
        && project.duration() == 0
        && let Some(frame_rate) = info.frame_rate
    {
        project.fps = frame_rate;
    }
    let duration_seconds = if info.duration > 0.0 {
        info.duration
    } else {
        5.0
    };
    let duration = time_to_frame(duration_seconds, project.fps)?.max(1);
    if info.has_video {
        project.add_media(TrackKind::Video, path.to_path_buf(), 0, 0, duration)?;
        if info.has_audio {
            project.add_media(TrackKind::Audio, path.to_path_buf(), 0, 0, duration)?;
        }
    } else if info.has_audio {
        project.add_media(TrackKind::Audio, path.to_path_buf(), 0, 0, duration)?;
    } else {
        bail!("{} contains neither audio nor video", path.display());
    }
    Ok(())
}

fn load_project(paths: &[PathBuf]) -> Result<Project> {
    let mut project = Project::new("NeLe project");
    for path in paths {
        add_media_to_project(&mut project, path)?;
    }
    Ok(project)
}

fn run_cli(args: &[String]) -> Result<bool> {
    let Some(command) = args.first().map(String::as_str) else {
        return Ok(false);
    };
    if command != "export" && command != "preview" {
        return Ok(false);
    }
    match command {
        "export" => {
            if args.len() < 3 {
                bail!("usage: nele export OUTPUT.mp4 MEDIA...");
            }
            let output = PathBuf::from(&args[1]);
            let paths = args[2..].iter().map(PathBuf::from).collect::<Vec<_>>();
            let project = load_project(&paths)?;
            export_project(&project, &output)?;
            println!("Exported {}", output.display());
        }
        "preview" => {
            if args.len() < 4 {
                bail!("usage: nele preview OUTPUT.png TIME MEDIA...");
            }
            let output = PathBuf::from(&args[1]);
            let time: f64 = args[2].parse().context("invalid preview time")?;
            let paths = args[3..].iter().map(PathBuf::from).collect::<Vec<_>>();
            let project = load_project(&paths)?;
            let frame = time_to_frame(time, project.fps)?;
            render_preview(&project, frame, &output)?;
            println!(
                "Rendered {} at {}",
                output.display(),
                format_timecode(frame, project.fps)
            );
        }
        _ => unreachable!("command was checked above"),
    }
    Ok(true)
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if run_cli(&args)? {
        return Ok(());
    }
    let paths = args.iter().map(PathBuf::from).collect::<Vec<_>>();
    let initial = NeleApp::new(&paths);
    Application::with_platform(linux_platform(WindowingModes::WAYLAND))
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(900.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(|_| NeleApp {
                        editor: initial.editor.clone(),
                        status: initial.status.clone(),
                        preview: initial.preview.clone(),
                        pending_drag: None,
                        drag: None,
                        export_open: false,
                        export_path: initial.export_path.clone(),
                        export_width: initial.export_width,
                        export_height: initial.export_height,
                        export_focus: None,
                        root_focus: None,
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}
