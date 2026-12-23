use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use gpui::{
    App, AppContext, Application, Bounds, Context, IntoElement, ParentElement, QuitMode, Render,
    SharedString, Styled, TaskExt, Window, WindowBounds, WindowOptions, WindowingModes, div, img,
    prelude::*, px, rgb, size,
};
use gpui_platform_linux::linux_platform;
use nele::ffmpeg::{export_project, probe, render_preview};
use nele::timeline::{
    Clip, ClipId, Frame, Project, Track, TrackKind, format_timecode, time_to_frame,
};

const PIXELS_PER_SECOND: f32 = 72.0;

fn one_second(project: &Project) -> Frame {
    time_to_frame(1.0, project.fps).unwrap_or(1)
}

#[derive(Clone, Copy)]
struct DragClip {
    clip_id: ClipId,
    kind: TrackKind,
}

impl Render for DragClip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(120.0))
            .h(px(42.0))
            .bg(rgb(0x7c3aed))
            .text_color(rgb(0xffffff))
            .child(format!("Clip {}", self.clip_id))
    }
}

struct NeleApp {
    project: Project,
    selected: Option<ClipId>,
    status: SharedString,
    preview: Option<PathBuf>,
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
            project,
            selected: None,
            status,
            preview: None,
        }
    }

    fn selected_clip(&self) -> Option<Clip> {
        self.selected.and_then(|id| self.project.clip(id).cloned())
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let output = std::env::temp_dir().join("nele-preview.png");
        let frame = self.project.playhead;
        match render_preview(&self.project, frame, &output) {
            Ok(()) => {
                self.preview = Some(output);
                self.status = format!(
                    "Preview updated at {}",
                    format_timecode(frame, self.project.fps)
                )
                .into();
            }
            Err(error) => self.status = format!("Preview: {error}").into(),
        }
        cx.notify();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let output = PathBuf::from("NeLe-export.mp4");
        match export_project(&self.project, &output) {
            Ok(()) => self.status = format!("Exported {}", output.display()).into(),
            Err(error) => self.status = format!("Export: {error}").into(),
        }
        cx.notify();
    }

    fn split_selected(&mut self, cx: &mut Context<Self>) {
        let result = self
            .selected
            .ok_or_else(|| anyhow::anyhow!("select a clip first"))
            .and_then(|id| {
                self.project
                    .split_clip(id, self.project.playhead)
                    .map(|_| ())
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
        let one_second = one_second(&self.project);
        let (fade_in, fade_out) = if incoming {
            (one_second, clip.fade_out)
        } else {
            (clip.fade_in, one_second)
        };
        match self.project.set_fade(clip.id, fade_in, fade_out) {
            Ok(()) => {
                self.status = if incoming {
                    "Fade in added"
                } else {
                    "Fade out added"
                }
                .into()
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
        match self
            .project
            .set_dissolve_in(clip.id, one_second(&self.project))
        {
            Ok(()) => self.status = "Dissolve added (one-second overlap)".into(),
            Err(error) => self.status = error.to_string().into(),
        }
        cx.notify();
    }

    fn clip_element(&self, clip: &Clip, kind: TrackKind, cx: &Context<Self>) -> impl IntoElement {
        let clip_id = clip.id;
        let selected = self.selected == Some(clip_id);
        let color = match (kind, selected) {
            (TrackKind::Video, true) => rgb(0xa78bfa),
            (TrackKind::Video, false) => rgb(0x7c3aed),
            (TrackKind::Audio, true) => rgb(0x34d399),
            (TrackKind::Audio, false) => rgb(0x059669),
        };
        let start_seconds = self.project.fps.frame_to_time(clip.start) as f32;
        let duration_seconds = self.project.fps.frame_to_time(clip.duration) as f32;
        div()
            .id(("clip", clip_id))
            .ml(px((start_seconds * PIXELS_PER_SECOND).max(0.0)))
            .w(px((duration_seconds * PIXELS_PER_SECOND).max(48.0)))
            .h(px(42.0))
            .m_1()
            .rounded_md()
            .bg(color)
            .text_color(rgb(0xffffff))
            .text_sm()
            .cursor_move()
            .child(
                clip.source
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(clip_id);
                this.status = format!("Selected clip {clip_id}").into();
                cx.notify();
            }))
            .on_drag(DragClip { clip_id, kind }, |drag, _position, _, cx| {
                cx.new(|_| *drag)
            })
    }

    fn drop_slot(&self, track: &Track, slot: usize, cx: &Context<Self>) -> impl IntoElement {
        let track_id = track.id;
        let kind = track.kind;
        let start = slot as Frame * one_second(&self.project);
        div()
            .id(("drop", track_id as usize * 60 + slot))
            .w(px(72.0))
            .h(px(42.0))
            .border_1()
            .border_color(rgb(0x374151))
            .on_drop(cx.listener(move |this, drag: &DragClip, _, cx| {
                if drag.kind != kind {
                    this.status = "Use a matching video or audio track".into();
                } else {
                    match this
                        .project
                        .move_clip_to_track(drag.clip_id, track_id, start)
                    {
                        Ok(()) => {
                            this.selected = Some(drag.clip_id);
                            this.status = format!(
                                "Moved clip to {}",
                                format_timecode(start, this.project.fps)
                            )
                            .into();
                        }
                        Err(error) => this.status = error.to_string().into(),
                    }
                }
                cx.notify();
            }))
    }

    fn track_element(&self, track: &Track, cx: &Context<Self>) -> impl IntoElement {
        let clips = track
            .clips
            .iter()
            .map(|clip| self.clip_element(clip, track.kind, cx));
        let slots = (0..60).map(|slot| self.drop_slot(track, slot, cx));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().text_color(rgb(0xd1d5db)).child(format!(
                "{} · {} clips",
                track.name,
                track.clips.len()
            )))
            .child(div().flex().children(clips))
            .child(div().flex().children(slots))
    }
}

impl Render for NeleApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut preview = div()
            .w_full()
            .h(px(280.0))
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

        let tracks = self.project.tracks.clone();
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
                    .child(div().text_2xl().child("NeLe · simple NLE"))
                    .child(div().text_sm().child(format!(
                        "Playhead: {}",
                        format_timecode(self.project.playhead, self.project.fps)
                    ))),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .id("preview")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.update_preview(cx)))
                            .child("Preview"),
                    )
                    .child(
                        div()
                            .id("split")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.split_selected(cx)))
                            .child("Split"),
                    )
                    .child(
                        div()
                            .id("fade-in")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.fade_selected(true, cx)))
                            .child("Fade in"),
                    )
                    .child(
                        div()
                            .id("fade-out")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.fade_selected(false, cx)))
                            .child("Fade out"),
                    )
                    .child(
                        div()
                            .id("dissolve")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.dissolve_selected(cx)))
                            .child("Dissolve"),
                    )
                    .child(
                        div()
                            .id("export")
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(rgb(0x374151))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.export(cx)))
                            .child("Export"),
                    ),
            )
            .child(preview)
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child(self.status.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(tracks.iter().map(|track| self.track_element(track, cx))),
            )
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
                        project: initial.project.clone(),
                        selected: initial.selected,
                        status: initial.status.clone(),
                        preview: initial.preview.clone(),
                    })
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}
