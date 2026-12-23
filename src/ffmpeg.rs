use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::timeline::{Project, TrackKind};

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub duration: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub has_video: bool,
    pub has_audio: bool,
}

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    format: ProbeFormat,
    #[serde(default)]
    streams: Vec<ProbeStream>,
}

#[derive(Debug, Deserialize)]
struct ProbeFormat {
    duration: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ExportPlan {
    pub inputs: Vec<PathBuf>,
    pub filter_graph: String,
    pub duration: f64,
    pub video_label: String,
    pub audio_label: String,
}

/// Read duration and stream information using ffprobe.
pub fn probe(path: &Path) -> Result<MediaInfo> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,width,height",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("could not run ffprobe for {}", path.display()))?;
    if !output.status.success() {
        bail!(
            "ffprobe failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let probe: ProbeOutput = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("invalid ffprobe output for {}", path.display()))?;
    let duration = probe
        .format
        .duration
        .as_deref()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let video = probe
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("video"));
    let audio = probe
        .streams
        .iter()
        .any(|stream| stream.codec_type.as_deref() == Some("audio"));
    Ok(MediaInfo {
        duration,
        width: video.and_then(|stream| stream.width),
        height: video.and_then(|stream| stream.height),
        has_video: video.is_some(),
        has_audio: audio,
    })
}

/// Decode one frame to a PNG file. This is used by the simple GPUI preview.
pub fn extract_frame(source: &Path, timestamp: f64, output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let output_bytes = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-ss",
            &format!("{:.3}", timestamp.max(0.0)),
            "-i",
        ])
        .arg(source)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=960:-2",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output()
        .with_context(|| format!("could not run ffmpeg for {}", source.display()))?;
    if !output_bytes.status.success() || output_bytes.stdout.is_empty() {
        bail!(
            "could not decode a frame from {}: {}",
            source.display(),
            String::from_utf8_lossy(&output_bytes.stderr).trim()
        );
    }
    fs::write(output, output_bytes.stdout)
        .with_context(|| format!("could not write preview {}", output.display()))?;
    Ok(())
}

/// Build an FFmpeg filter graph for the complete project.
///
/// Video clips are overlaid on a black base. Alpha fades provide both fades
/// and dissolves; audio clips are mixed independently on the audio timeline.
pub fn plan_export(project: &Project, width: u32, height: u32, fps: u32) -> Result<ExportPlan> {
    build_plan(project, width, height, fps, true)
}

fn build_plan(
    project: &Project,
    width: u32,
    height: u32,
    fps: u32,
    include_audio: bool,
) -> Result<ExportPlan> {
    if width == 0 || height == 0 || fps == 0 {
        bail!("export dimensions and fps must be greater than zero");
    }
    let duration = project.duration();
    if duration <= 0.0 {
        bail!("add at least one clip before exporting");
    }

    let mut inputs = Vec::<PathBuf>::new();
    for clip in project.tracks.iter().flat_map(|track| track.clips.iter()) {
        if !inputs.contains(&clip.source) {
            inputs.push(clip.source.clone());
        }
    }
    let mut media = HashMap::new();
    for input in &inputs {
        media.insert(input.clone(), probe(input)?);
    }

    let input_index = |path: &Path| {
        inputs
            .iter()
            .position(|input| input == path)
            .expect("all clip sources were added to inputs")
    };
    let mut filters = vec![format!(
        "color=c=black:s={width}x{height}:r={fps}:d={duration}[base]"
    )];
    let mut video_labels = Vec::<String>::new();
    let mut audio_labels = Vec::<String>::new();

    for track in &project.tracks {
        for clip in &track.clips {
            let info = media
                .get(&clip.source)
                .expect("every clip source was probed");
            let input = input_index(&clip.source);
            let fade_in = clip.fade_in.max(clip.dissolve_in);
            let fade_out = clip.fade_out.max(clip.dissolve_out);
            match track.kind {
                TrackKind::Video => {
                    if !info.has_video {
                        bail!("{} has no video stream", clip.source.display());
                    }
                    let mut chain = format!(
                        "[{input}:v:0]trim=start={}:duration={},setpts=PTS-STARTPTS,scale={width}:{height},format=rgba",
                        clip.source_in, clip.duration
                    );
                    if fade_in > 0.0 {
                        chain.push_str(&format!(",fade=t=in:st=0:d={fade_in}:alpha=1"));
                    }
                    if fade_out > 0.0 {
                        chain.push_str(&format!(
                            ",fade=t=out:st={}:d={fade_out}:alpha=1",
                            (clip.duration - fade_out).max(0.0)
                        ));
                    }
                    chain.push_str(&format!(
                        ",setpts=PTS-STARTPTS+{}/TB[v{}]",
                        clip.start, clip.id
                    ));
                    filters.push(chain);
                    video_labels.push(format!("v{}", clip.id));
                }
                TrackKind::Audio => {
                    if !include_audio {
                        continue;
                    }
                    if !info.has_audio {
                        bail!("{} has no audio stream", clip.source.display());
                    }
                    let mut chain = format!(
                        "[{input}:a:0]atrim=start={}:duration={},asetpts=PTS-STARTPTS",
                        clip.source_in, clip.duration
                    );
                    if fade_in > 0.0 {
                        chain.push_str(&format!(",afade=t=in:st=0:d={fade_in}"));
                    }
                    if fade_out > 0.0 {
                        chain.push_str(&format!(
                            ",afade=t=out:st={}:d={fade_out}",
                            (clip.duration - fade_out).max(0.0)
                        ));
                    }
                    chain.push_str(&format!(
                        ",asetpts=PTS-STARTPTS+{}/TB[a{}]",
                        clip.start, clip.id
                    ));
                    filters.push(chain);
                    audio_labels.push(format!("a{}", clip.id));
                }
            }
        }
    }

    let mut current_video = "base".to_string();
    for (index, label) in video_labels.iter().enumerate() {
        let output = if index + 1 == video_labels.len() {
            "vout".to_string()
        } else {
            format!("v{index}_overlay")
        };
        filters.push(format!(
            "[{current_video}][{label}]overlay=x=0:y=0:eof_action=pass[{output}]"
        ));
        current_video = output;
    }
    let video_label = if video_labels.is_empty() {
        "base".to_string()
    } else {
        current_video
    };

    let audio_label = if include_audio {
        // A silent base gives amix a fixed duration even when the timeline has
        // no audio clips or when an audio clip is shorter than the project.
        filters.push(format!(
            "anullsrc=r=48000:cl=stereo,atrim=duration={duration}[a_base]"
        ));
        let mut current_audio = "a_base".to_string();
        for (index, label) in audio_labels.iter().enumerate() {
            let output = if index + 1 == audio_labels.len() {
                "aout".to_string()
            } else {
                format!("a{index}_mix")
            };
            filters.push(format!(
                "[{current_audio}][{label}]amix=inputs=2:duration=first:normalize=0[{output}]"
            ));
            current_audio = output;
        }
        if audio_labels.is_empty() {
            "a_base".to_string()
        } else {
            current_audio
        }
    } else {
        String::new()
    };

    Ok(ExportPlan {
        inputs,
        filter_graph: filters.join(";"),
        duration,
        video_label,
        audio_label,
    })
}

/// Render the project with FFmpeg. The caller chooses the output container;
/// MP4/H.264/AAC is the default for the desktop application.
pub fn export_project(project: &Project, output: &Path) -> Result<()> {
    let plan = plan_export(project, 1280, 720, 30)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut command = Command::new("ffmpeg");
    command.arg("-y");
    for input in &plan.inputs {
        command.arg("-i").arg(input);
    }
    let result = command
        .arg("-filter_complex")
        .arg(&plan.filter_graph)
        .arg("-map")
        .arg(format!("[{}]", plan.video_label))
        .arg("-map")
        .arg(format!("[{}]", plan.audio_label))
        .arg("-t")
        .arg(format!("{:.3}", plan.duration))
        .args([
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-movflags",
            "+faststart",
        ])
        .arg(output)
        .output()
        .with_context(|| format!("could not run ffmpeg for {}", output.display()))?;
    if !result.status.success() {
        bail!(
            "FFmpeg export failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(())
}

/// Render a single composited project frame, including fades and dissolves.
pub fn render_preview(project: &Project, time: f64, output: &Path) -> Result<()> {
    let plan = build_plan(project, 960, 540, 30, false)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let mut command = Command::new("ffmpeg");
    command.arg("-y");
    for input in &plan.inputs {
        command.arg("-i").arg(input);
    }
    let result = command
        .arg("-filter_complex")
        .arg(&plan.filter_graph)
        .arg("-map")
        .arg(format!("[{}]", plan.video_label))
        .arg("-ss")
        .arg(format!("{:.3}", time.clamp(0.0, plan.duration)))
        .args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .output()
        .context("could not run FFmpeg preview")?;
    if !result.status.success() || result.stdout.is_empty() {
        bail!(
            "FFmpeg preview failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    fs::write(output, result.stdout)
        .with_context(|| format!("could not write preview {}", output.display()))?;
    Ok(())
}
