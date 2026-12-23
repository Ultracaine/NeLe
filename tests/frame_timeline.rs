use std::path::PathBuf;

use nele::{
    ClipId, FrameRate, Project, TrackKind, format_timecode, frame_to_microseconds, frame_to_time,
    time_to_frame,
};

#[test]
fn public_frame_conversion_api_is_rational() {
    let fps = FrameRate::new(30000, 1001).unwrap();
    assert_eq!(time_to_frame(1.0, fps).unwrap(), 30);
    assert!((frame_to_time(30, fps) - 1.001).abs() < 1e-9);
    assert_eq!(frame_to_microseconds(30, fps), 1_001_000);
    assert_eq!(format_timecode(30, fps), "00:00:01:00");
    assert!(FrameRate::new(0, 1).is_err());
    assert!(time_to_frame(-1.0, fps).is_err());
}

#[test]
fn split_and_trim_use_frame_coordinates() {
    let mut project = Project::with_frame_rate("test", FrameRate::new(60, 1).unwrap()).unwrap();
    let first: ClipId = project
        .add_media(TrackKind::Video, PathBuf::from("input.mp4"), 120, 60, 240)
        .unwrap();
    let second = project.split_clip(first, 180).unwrap();
    assert_eq!(project.clip(first).unwrap().start, 120);
    assert_eq!(project.clip(first).unwrap().duration, 60);
    assert_eq!(project.clip(first).unwrap().source_out, 120);
    assert_eq!(project.clip(second).unwrap().source_in, 120);
    assert_eq!(project.clip(second).unwrap().source_out, 300);

    project.trim_clip(second, 150, 210).unwrap();
    assert_eq!(project.clip(second).unwrap().duration, 60);
    assert_eq!(project.clip(second).unwrap().source_in, 150);
    assert_eq!(project.clip(second).unwrap().source_out, 210);
}

#[test]
fn project_serializes_frame_rate_and_playhead() {
    let mut project =
        Project::with_frame_rate("test", FrameRate::new(30000, 1001).unwrap()).unwrap();
    project.playhead = 30;
    let encoded = serde_json::to_string(&project).unwrap();
    let decoded: Project = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.fps, FrameRate::new(30000, 1001).unwrap());
    assert_eq!(decoded.playhead, 30);
}
