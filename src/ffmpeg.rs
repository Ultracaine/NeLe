use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::timeline::{Frame, FrameRate, Project, TrackKind, frame_to_time};

#[derive(Debug, Clone)]
pub struct MediaInfo {
    /// Duration in seconds, as reported by ffprobe.
    pub duration: f64,
    /// Exact video rate when ffprobe provides one.
    pub frame_rate: Option<FrameRate>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub has_video: bool,
    pub has_audio: bool,
}

impl MediaInfo {
    pub fn duration_in_frames(&self, fps: FrameRate) -> Result<Frame> {
        crate::timeline::time_to_frame(self.duration, fps)
    }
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
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExportPlan {
    pub inputs: Vec<PathBuf>,
    pub filter_graph: String,
    /// Project duration in frames.
    pub duration: Frame,
    pub fps: FrameRate,
    pub video_label: String,
    pub audio_label: String,
}

impl ExportPlan {
    pub fn duration_seconds(&self) -> f64 {
        frame_to_time(self.duration, self.fps)
    }
}

fn parse_frame_rate(value: &str) -> Option<FrameRate> {
    value.parse::<FrameRate>().ok()
}

/// Read duration, stream information and the exact video frame rate using
/// ffprobe. `avg_frame_rate` is preferred because it describes the stream's
/// average cadence; `r_frame_rate` is the fallback for variable-rate files.
pub fn probe(path: &Path) -> Result<MediaInfo> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,width,height,avg_frame_rate,r_frame_rate",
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
    let frame_rate = video.and_then(|stream| {
        stream
            .avg_frame_rate
            .as_deref()
            .and_then(parse_frame_rate)
            .or_else(|| stream.r_frame_rate.as_deref().and_then(parse_frame_rate))
    });
    Ok(MediaInfo {
        duration,
        frame_rate,
        width: video.and_then(|stream| stream.width),
        height: video.and_then(|stream| stream.height),
        has_video: video.is_some(),
        has_audio: audio,
    })
}

/// Format a frame timestamp for FFmpeg without accumulating floating-point
/// rounding error from frame to frame. Nine decimal places also preserve
/// fractional rates such as 30000/1001 at microsecond-scale precision.
pub fn ffmpeg_timestamp(frame: Frame, fps: FrameRate) -> String {
    format!("{:.9}", frame_to_time(frame, fps))
}

/// Decode one frame to a PNG file. This low-level helper accepts seconds at
/// the FFmpeg boundary; use `extract_frame_at` for frame-based callers.
pub fn extract_frame(source: &Path, timestamp: f64, output: &Path) -> Result<()> {
    extract_frame_inner(source, &format!("{:.9}", timestamp.max(0.0)), output)
}

/// Decode exactly one project frame to a PNG file.
pub fn extract_frame_at(source: &Path, frame: Frame, fps: FrameRate, output: &Path) -> Result<()> {
    extract_frame_inner(source, &ffmpeg_timestamp(frame, fps), output)
}

fn extract_frame_inner(source: &Path, timestamp: &str, output: &Path) -> Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let output_bytes = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(source)
        .args([
            "-ss",
            timestamp,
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
/// All timeline calculations use the project's rational frame rate.
pub fn plan_export(project: &Project, width: u32, height: u32) -> Result<ExportPlan> {
    build_plan(project, width, height, true)
}

fn build_plan(
    project: &Project,
    width: u32,
    height: u32,
    include_audio: bool,
) -> Result<ExportPlan> {
    if width == 0 || height == 0 {
        bail!("export dimensions must be greater than zero");
    }
    if project.fps.numerator == 0 || project.fps.denominator == 0 {
        bail!("project frame rate must be greater than zero");
    }
    let fps = project.fps;
    let duration = project.duration();
    if duration == 0 {
        bail!("add at least one clip before exporting");
    }
    let duration_timestamp = ffmpeg_timestamp(duration, fps);
    let rate = format!("{}/{}", fps.numerator, fps.denominator);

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
        "color=c=black:s={width}x{height}:r={rate}:d={duration_timestamp}[base]"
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
                    let source_in = ffmpeg_timestamp(clip.source_in, fps);
                    let source_out = ffmpeg_timestamp(clip.source_out, fps);
                    let mut chain = format!(
                        "[{input}:v:0]trim=start={source_in}:end={source_out},setpts=PTS-STARTPTS,scale={width}:{height},format=rgba"
                    );
                    if fade_in > 0 {
                        chain.push_str(&format!(
                            ",fade=t=in:st=0:d={}",
                            ffmpeg_timestamp(fade_in, fps)
                        ));
                        chain.push_str(":alpha=1");
                    }
                    if fade_out > 0 {
                        chain.push_str(&format!(
                            ",fade=t=out:st={}:d={}:alpha=1",
                            ffmpeg_timestamp(clip.duration - fade_out, fps),
                            ffmpeg_timestamp(fade_out, fps)
                        ));
                    }
                    chain.push_str(&format!(
                        ",setpts=PTS-STARTPTS+{}/TB[v{}]",
                        ffmpeg_timestamp(clip.start, fps),
                        clip.id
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
                    let source_in = ffmpeg_timestamp(clip.source_in, fps);
                    let source_out = ffmpeg_timestamp(clip.source_out, fps);
                    let mut chain = format!(
                        "[{input}:a:0]atrim=start={source_in}:end={source_out},asetpts=PTS-STARTPTS"
                    );
                    if fade_in > 0 {
                        chain.push_str(&format!(
                            ",afade=t=in:st=0:d={}",
                            ffmpeg_timestamp(fade_in, fps)
                        ));
                    }
                    if fade_out > 0 {
                        chain.push_str(&format!(
                            ",afade=t=out:st={}:d={}",
                            ffmpeg_timestamp(clip.duration - fade_out, fps),
                            ffmpeg_timestamp(fade_out, fps)
                        ));
                    }
                    chain.push_str(&format!(
                        ",asetpts=PTS-STARTPTS+{}/TB[a{}]",
                        ffmpeg_timestamp(clip.start, fps),
                        clip.id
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
            "[{current_video}][{label}]overlay=x=0:y=0:eof_action=pass:repeatlast=0[{output}]"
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
            "anullsrc=r=48000:cl=stereo,atrim=duration={duration_timestamp}[a_base]"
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
        fps,
        video_label,
        audio_label,
    })
}

/// Render the project with FFmpeg at the desktop default resolution.
pub fn export_project(project: &Project, output: &Path) -> Result<()> {
    export_project_with_resolution(project, output, 1280, 720)
}

/// Render the project with FFmpeg at a caller-selected resolution.
/// MP4/H.264/AAC is the default output format.
pub fn export_project_with_resolution(
    project: &Project,
    output: &Path,
    width: u32,
    height: u32,
) -> Result<()> {
    let plan = plan_export(project, width, height)?;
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
        .arg(ffmpeg_timestamp(plan.duration, plan.fps))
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
pub fn render_preview(project: &Project, frame: Frame, output: &Path) -> Result<()> {
    let plan = build_plan(project, 960, 540, false)?;
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let frame = frame.min(plan.duration.saturating_sub(1));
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
        .arg(ffmpeg_timestamp(frame, plan.fps))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_timestamps_use_the_rational_frame_rate() {
        let fps = FrameRate::new(30, 1).unwrap();
        assert_eq!(ffmpeg_timestamp(0, fps), "0.000000000");
        assert_eq!(ffmpeg_timestamp(15, fps), "0.500000000");
        let ntsc = FrameRate::new(30000, 1001).unwrap();
        assert_eq!(ffmpeg_timestamp(30, ntsc), "1.001000000");
    }
}
