use std::path::PathBuf;

use nele::{EditorState, Project, TrackKind};

fn project_with_clip() -> (Project, u64) {
    let mut project = Project::new("editor integration");
    let clip_id = project
        .add_media(TrackKind::Video, PathBuf::from("input.mp4"), 100, 50, 300)
        .unwrap();
    (project, clip_id)
}

#[test]
fn editor_history_coalesces_drag_and_supports_redo() {
    let (project, clip_id) = project_with_clip();
    let mut editor = EditorState::new(project);
    editor.select(Some(clip_id));
    let before = editor.begin_edit();
    editor.project_mut().move_clip(clip_id, 180).unwrap();
    editor.project_mut().move_clip(clip_id, 200).unwrap();
    assert!(editor.commit_edit(before));
    assert_eq!(editor.project().clip(clip_id).unwrap().start, 200);

    assert!(editor.undo());
    assert_eq!(editor.project().clip(clip_id).unwrap().start, 100);
    assert!(editor.redo());
    assert_eq!(editor.project().clip(clip_id).unwrap().start, 200);
}

#[test]
fn editor_trim_preserves_the_opposite_source_edge() {
    let (project, clip_id) = project_with_clip();
    let mut editor = EditorState::new(project);
    editor.trim_clip_start(clip_id, 140).unwrap();
    let clip = editor.project().clip(clip_id).unwrap();
    assert_eq!(clip.start, 140);
    assert_eq!(clip.end(), 400);
    assert_eq!(clip.source_in, 90);
    assert_eq!(clip.source_out, 350);

    editor.trim_clip_end(clip_id, 300).unwrap();
    let clip = editor.project().clip(clip_id).unwrap();
    assert_eq!(clip.start, 140);
    assert_eq!(clip.source_in, 90);
    assert_eq!(clip.duration, 160);
    assert_eq!(clip.source_out, 250);
}

#[test]
fn editor_discrete_edits_are_undoable() {
    let (mut project, clip_id) = project_with_clip();
    project.playhead = 180;
    let mut editor = EditorState::new(project);
    editor.select(Some(clip_id));
    editor
        .edit(|project| project.split_clip(clip_id, project.playhead).map(|_| ()))
        .unwrap();
    assert_eq!(editor.project().tracks[0].clips.len(), 2);
    assert!(editor.undo());
    assert_eq!(editor.project().tracks[0].clips.len(), 1);
    assert!(editor.redo());
    assert_eq!(editor.project().tracks[0].clips.len(), 2);
}
