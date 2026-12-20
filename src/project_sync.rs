//! Small, transport-neutral project edits for LAN collaboration.
//! Paths address the serialized document rather than UI selection indices.
//! This keeps erasing, keyframes, layer changes, text and project settings in one pipeline.
//! Independent edits to different fields/frames can be merged by the host.
use crate::project::AniProject;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ProjectEdit {
    Ink(crate::online_ink::Change),
    Set { path: Vec<String>, value: Value },
    Delete { path: Vec<String> },
    Insert { path: Vec<String>, index: usize, value: Value },
    Remove { path: Vec<String>, index: usize },
}

impl ProjectEdit {
    fn path(&self) -> &[String] {
        match self {
            Self::Ink(_) => &[],
            Self::Set {path,..}| Self::Delete {path}| Self::Insert {path,..}| Self::Remove {path,..} => path,
        }
    }
}

pub fn affects_playback(edits: &[ProjectEdit]) -> bool {
    edits.iter().any(|edit|matches!(edit.path().first().map(String::as_str),
        Some("fps"|"audio_tracks"|"total_frames")))
}

pub fn invalidates_targets(edits: &[ProjectEdit]) -> bool {
    edits.iter().any(|edit|{
        let path=edit.path();
        match path.first().map(String::as_str) {
            Some("layers") => path.len()<=2 || matches!(path[2].as_str(),"locked"|"is_guide"|"is_pose_rig"),
            Some("width"|"height")=>true,
            Some("audio_tracks")=>path.len()<=2,
            _=>false,
        }
    })
}

// Find the earliest single contiguous change. Matching the suffix once
// avoids comparing every prefix on each new stroke of a long drawing.
fn splice_index(short: &[Value],long: &[Value]) -> Option<usize> {
    let suffix=short.iter().rev().zip(long.iter().rev()).take_while(|(a,b)|a==b).count();
    let at=short.len()-suffix;
    (short[..at]==long[..at]).then_some(at)
}

fn diff_value(old: &Value, new: &Value, path: &mut Vec<String>, ops: &mut Vec<ProjectEdit>) {
    if old == new { return; }
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for key in a.keys().filter(|key| !b.contains_key(*key)) {
                let mut child = path.clone();
                child.push(key.to_string());
                ops.push(ProjectEdit::Delete { path: child });
            }
            for (key, value) in b {
                path.push(key.clone());
                match a.get(key) {
                    Some(prior) => diff_value(prior, value, path, ops),
                    None => ops.push(ProjectEdit::Set { path: path.clone(), value: value.clone() }),
                }
                path.pop();
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if b.len() > a.len() {
                let count = b.len() - a.len();
                if let Some(at)=splice_index(a,b) {
                    for (offset,item) in b[at..at+count].iter().enumerate() {
                        ops.push(ProjectEdit::Insert {path:path.clone(),index:at+offset,value:item.clone()});
                    }
                    return;
                }
            } else if a.len()>b.len() {
                if let Some(at)=splice_index(b,a) {
                    for _ in b.len()..a.len() {
                        ops.push(ProjectEdit::Remove {path:path.clone(),index:at});
                    }
                    return;
                }
            } else {
                for (idx, (before, after)) in a.iter().zip(b.iter()).enumerate() {
                    path.push(idx.to_string());
                    diff_value(before, after, path, ops);
                    path.pop();
                }
                return;
            }
            // Ambiguous multi-element transformation: replace just this array.
            ops.push(ProjectEdit::Set { path: path.clone(), value: new.clone() });
        }
        _ => ops.push(ProjectEdit::Set { path: path.clone(), value: new.clone() }),
    }
}

#[cfg(test)]
pub fn diff_projects(old: &AniProject, new: &AniProject) -> Result<Vec<ProjectEdit>, String> {
    if let Some(change)=crate::online_ink::Change::between(old,new) {
        return Ok(vec![ProjectEdit::Ink(change)]);
    }
    structural_diff(old,new)
}

pub fn structural_diff(old:&AniProject,new:&AniProject)->Result<Vec<ProjectEdit>,String>{
    let before = serde_json::to_value(old).map_err(|e| e.to_string())?;
    let after = serde_json::to_value(new).map_err(|e| e.to_string())?;
    let mut ops = Vec::new();
    diff_value(&before, &after, &mut Vec::new(), &mut ops);
    Ok(ops)
}

fn at_path_mut<'a>(root: &'a mut Value, path: &[String]) -> Result<&'a mut Value, String> {
    let mut node = root;
    for key in path {
        node = match node {
            Value::Object(map) => map.get_mut(key).ok_or_else(|| format!("Missing field: {key}"))?,
            Value::Array(array) => {
                let index = key.parse::<usize>().map_err(|_| "Invalid array index")?;
                array.get_mut(index).ok_or("Array index out of bounds")?
            }
            _ => return Err("Edit path traverses a scalar".into()),
        };
    }
    Ok(node)
}

fn set_value(root: &mut Value, path: &[String], value: Value, delete: bool) -> Result<(), String> {
    let (last, parent) = path.split_last().ok_or("Refusing to replace whole project")?;
    match at_path_mut(root, parent)? {
        Value::Object(map) => {
            if delete {
                if map.remove(last).is_none() { return Err("Missing field for deletion".into()); }
            } else { map.insert(last.clone(), value); }
        }
        Value::Array(items) => {
            let index = last.parse::<usize>().map_err(|_| "Invalid array index")?;
            if index >= items.len() { return Err("Array index out of bounds".into()); }
            if delete { items.remove(index); } else { items[index] = value; }
        }
        _ => return Err("Edit parent is not a collection".into()),
    }
    Ok(())
}

pub fn can_rebase(doc:&AniProject,current:&AniProject,edits:&[ProjectEdit])->bool {
    if matches!(edits,[ProjectEdit::Ink(_)]) {return true;}
    // Indexed erasing / node operations can only cross history with the same target.
    edits.iter().all(|op|{
        let p=op.path();
        if p.first().is_none_or(|s|s!="layers") {return false;}
        let Some(layer)=p.get(1).and_then(|s|s.parse::<usize>().ok()) else{return false;};
        if p.get(2).is_none_or(|s|s!="keyframes"){return p.len()==3;}
        let Some(k)=p.get(3).and_then(|s|s.parse::<usize>().ok()) else{return false;};
        doc.layers.get(layer).and_then(|l|l.keyframes.get(&k))==
            current.layers.get(layer).and_then(|l|l.keyframes.get(&k))
    })
}

pub fn apply_edits(project: &mut AniProject, ops: &[ProjectEdit]) -> Result<(), String> {
    if let [ProjectEdit::Ink(change)]=ops {return change.apply(project);}
    if ops.len() > 20_000 { return Err("Too many edits in a single batch".into()); }
    let mut root = serde_json::to_value(&*project).map_err(|e| e.to_string())?;
    for op in ops {
        match op {
            ProjectEdit::Ink(_) => return Err("Mixed ink batch".into()),
            ProjectEdit::Set { path, value } => set_value(&mut root, path, value.clone(), false)?,
            ProjectEdit::Delete { path } => set_value(&mut root, path, Value::Null, true)?,
            ProjectEdit::Insert { path, index, value } => {
                let items = at_path_mut(&mut root, path)?.as_array_mut()
                    .ok_or("Insert target is not an array")?;
                if *index > items.len() { return Err("Insert index out of bounds".into()); }
                items.insert(*index, value.clone());
            }
            ProjectEdit::Remove { path, index } => {
                let items = at_path_mut(&mut root, path)?.as_array_mut()
                    .ok_or("Remove target is not an array")?;
                if *index >= items.len() { return Err("Remove index out of bounds".into()); }
                items.remove(*index);
            }
        }
    }
    // A malicious or outdated peer must not be able to destroy the live document.
    let updated: AniProject = serde_json::from_value(root).map_err(|e| e.to_string())?;
    if updated.layers.is_empty() || updated.layers.len() > 256 ||
        updated.width == 0 || updated.height == 0 ||
        updated.width > 16_384 || updated.height > 16_384 ||
        updated.total_frames == 0 || updated.total_frames > 20_000 ||
        updated.layers.iter().any(|l| l.keyframes.keys().any(|f| *f == 0 || *f > 20_000)) {
        return Err("Invalid project dimensions, layers or frames".into());
    }
    crate::persistence::validate_project_bounds(&updated)?;
    // Existing local paths can move with their layers. A remote packet may
    // never introduce a new local file to open, including through a full Set.
    fn paths(doc:&AniProject) -> impl Iterator<Item=&str> {
        doc.audio_tracks.iter().map(|t|t.file_path.as_str())
            .chain(doc.layers.iter().flat_map(|l|l.keyframes.values())
                .flat_map(|f|f.media_items.iter()).map(|m|m.path.as_str()))
            .filter(|path| !path.is_empty())
    }
    let local:std::collections::HashSet<_>=paths(project).collect();
    if paths(&updated).any(|path|!local.contains(path)) {
        return Err("Remote media paths are not supported".into());
    }
    *project = updated;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::FrameData;

    #[test]
    fn synchronizes_layer_create_delete_and_frame_changes() {
        let base = AniProject::default();
        let mut edited = base.clone();
        let mut layer = edited.layers[0].clone();
        layer.name = "New layer".into();
        edited.layers.insert(0, layer);
        edited.layers[1].keyframes.insert(7, FrameData::default());
        edited.total_frames = 7;
        let ops = diff_projects(&base, &edited).unwrap();
        let mut replica = base.clone();
        apply_edits(&mut replica, &ops).unwrap();
        assert_eq!(serde_json::to_value(replica).unwrap(), serde_json::to_value(&edited).unwrap());

        let before_delete = edited.clone();
        edited.layers.remove(0);
        edited.layers[0].keyframes.remove(&7);
        edited.total_frames = 1;
        let reverse = diff_projects(&before_delete, &edited).unwrap();
        assert!(!reverse.is_empty());
        let mut replica = before_delete;
        apply_edits(&mut replica, &reverse).unwrap();
        assert_eq!(serde_json::to_value(replica).unwrap(), serde_json::to_value(edited).unwrap());
    }

    #[test]
    fn independent_keyframe_edits_merge_in_either_order() {
        let mut base = AniProject::default();
        base.total_frames = 10;
        let mut first = base.clone();
        let mut second = base.clone();
        first.layers[0].keyframes.insert(3, FrameData { label: "A".into(), ..Default::default() });
        second.layers[0].keyframes.insert(8, FrameData { label: "B".into(), ..Default::default() });
        let a = diff_projects(&base, &first).unwrap();
        let b = diff_projects(&base, &second).unwrap();
        let mut merged = base.clone();
        apply_edits(&mut merged, &a).unwrap();
        apply_edits(&mut merged, &b).unwrap();
        assert_eq!(merged.layers[0].keyframes.get(&3).unwrap().label, "A");
        assert_eq!(merged.layers[0].keyframes.get(&8).unwrap().label, "B");
    }

    #[test]
    fn eraser_removes_strokes_and_propagates_the_deletion() {
        use crate::project::{Stroke, StrokePoint};
        let mut before = AniProject::default();
        let dab = |x: f32| Stroke { ink_id: 0,
            points: vec![StrokePoint { x, y: 42.0, pressure: 1.0 }],
            color: [0, 0, 0, 255], fill_color: None, base_width: 4.0,
            is_vector: false, brush_preset: Default::default(), opacity: 1.0,
            brush_texture_id: None, tip_shape: Default::default(),
        };
        before.layers[0].keyframes.get_mut(&1).unwrap().strokes =
            vec![dab(10.0), dab(20.0), dab(30.0)];
        let mut erased = before.clone();
        erased.layers[0].keyframes.get_mut(&1).unwrap().strokes.remove(1);
        let edits = diff_projects(&before, &erased).expect("compute eraser edits");
        let mut peer = before.clone();
        apply_edits(&mut peer, &edits).expect("apply eraser edits on peer");
        let result = &peer.layers[0].keyframes[&1].strokes;
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].points[0].x, 10.0);
        assert_eq!(result[1].points[0].x, 30.0);
    }

    #[test]
    fn concurrent_stroke_appends_keep_both_items() {
        use crate::project::{Stroke, StrokePoint};
        let mut base = AniProject::default();
        let mut a = base.clone();
        let mut b = base.clone();
        let stroke = |x| Stroke { ink_id: 0,
            points: vec![StrokePoint { x, y: 10., pressure: 1. }],
            color: [0, 0, 0, 255], fill_color: None, base_width: 5.,
            is_vector: false, brush_preset: Default::default(), opacity: 1.,
            brush_texture_id: None, tip_shape: Default::default(),
        };
        a.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(stroke(11.));
        b.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(stroke(99.));
        let a_ops = diff_projects(&base, &a).unwrap();
        let b_ops = diff_projects(&base, &b).unwrap();
        apply_edits(&mut base, &a_ops).unwrap();
        apply_edits(&mut base, &b_ops).unwrap();
        assert_eq!(base.layers[0].keyframes[&1].strokes.len(), 2);
    }

    #[test]
    fn remote_edit_cannot_introduce_a_local_audio_path() {
        let mut before=AniProject::default();
        let mut after=before.clone();
        after.audio_tracks.push(serde_json::from_value(
            serde_json::json!({"file_path":"C:/private/track.wav"})).unwrap());
        let edits=diff_projects(&before,&after).unwrap();
        assert!(apply_edits(&mut before,&edits).is_err());
        assert!(before.audio_tracks.is_empty());
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    #[test]
    fn linear_splice_matches_original_order_including_repeated_values() {
        let values=|bits:usize,len:usize| (0..len).map(|i|Value::from((bits>>i)&1)).collect::<Vec<_>>();
        for n in 0..6 {
            for m in n+1..8 {
                for a in 0..1<<n {
                    for b in 0..1<<m {
                        let (x,y)=(values(a,n),values(b,m));
                        let expected=(0..=n).find(|&i|x[..i]==y[..i] && x[i..]==y[i+m-n..]);
                        assert_eq!(splice_index(&x,&y),expected);
                    }
                }
            }
        }
    }

    #[test]
    fn only_structural_changes_cancel_drawing_targets() {
        let delete=|path:&[&str]|ProjectEdit::Delete{path:path.iter().map(|s|s.to_string()).collect()};
        assert!(invalidates_targets(&[delete(&["layers","0"])]));
        assert!(affects_playback(&[delete(&["audio_tracks","0","gain"])]));
        let edit=delete(&["layers","0","keyframes","1","strokes","0"]);
        assert!(!invalidates_targets(std::slice::from_ref(&edit)));
        assert!(!affects_playback(&[edit]));
    }
}
