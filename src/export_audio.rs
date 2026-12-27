//! Match preview timing. Clips use one-based, inclusive frame numbers.
//! Round absolute frame boundaries once, including at fractional sample rates.
use crate::project::AudioTrack;
use std::{path::PathBuf, process::Command};

fn boundary(frame: usize, fps: u32) -> u64 {
    let fps = u64::from(fps.max(1));
    ((frame as u64).saturating_mul(48000).saturating_add(fps / 2)) / fps
}

#[derive(Debug, PartialEq)]
struct Clip {
    start: u64,
    samples: u64,
    gain: f32,
}

/// Intersect the clip with the inclusive export interval. Preserve its
/// original source offset even when the cut starts in the middle of speech.
fn portion(track:&AudioTrack,offset:usize,frames:usize,fps:u32)->Option<(Clip,u64)>{
    let source=track.start_frame.max(1)-1;
    let begin=source.max(offset);
    let end=track.end_frame.min(offset.saturating_add(frames));
    if begin>=end || track.muted || track.gain<=0. || !track.gain.is_finite(){return None}
    let start=boundary(begin,fps)-boundary(offset,fps);
    let samples=boundary(end,fps)-boundary(begin,fps);
    let skip=boundary(begin,fps)-boundary(source,fps);
    (samples>0).then_some((Clip{start,samples,gain:track.gain.min(2.)},skip))
}
#[cfg(test)]
fn window(track:&AudioTrack,frames:usize,fps:u32)->Option<Clip>{
    portion(track,0,frames,fps).map(|(c,_)|c)
}

pub fn active(tracks:&[AudioTrack],offset:usize,frames:usize,fps:u32)->usize{
    tracks.iter().filter(|t|portion(t,offset,frames,fps).is_some()).count()
}

/// Input zero is Stick's raw video stream. Paths are individual arguments.
/// Only numeric clip properties enter the filter graph.
pub fn configure(cmd: &mut Command, tracks: &[AudioTrack], offset:usize, frames: usize, fps: u32,
                 container: &str) -> Result<(), String> {
    let mut parts = Vec::new();
    let mut outputs = String::new();
    for (index, track) in tracks.iter().enumerate() {
        let Some((c,skip))=portion(track,offset,frames,fps) else {continue};
        let input = PathBuf::from(&track.file_path);
        if !input.is_file() {
            return Err(format!("Missing audio #{} ({}) — restore the file, mute this track or disable audio.\nملف الصوت مفقود. رجّع الملف أو اكتم المسار أو ألغِ تصدير الصوت.", index+1, track.name));
        }
        let path = std::path::absolute(&input).map_err(|e| e.to_string())?;
        cmd.args(["-protocol_whitelist","file","-i"]).arg(path);
        let i = parts.len() + 1;
        parts.push(format!("[{i}:a:0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,atrim=start_sample={skip}:end_sample={},asetpts=N/SR/TB,volume={:.6},adelay={}S:all=1[a{i}]", skip+c.samples, c.gain, c.start));
        outputs.push_str(&format!("[a{i}]"));
    }
    if parts.is_empty() {
        cmd.args(["-map", "0:v:0", "-an"]);
        return Ok(());
    }
    let count = parts.len();
    let duration = boundary(frames, fps);
    parts.push(format!("{outputs}amix=inputs={count}:duration=longest:normalize=0,apad=whole_len={duration},atrim=end_sample={duration}[mix]"));
    cmd.arg("-filter_complex").arg(parts.join(";"))
        .args(["-map","0:v:0","-map","[mix]","-ar","48000","-ac","2"]);
    match container {
        "webm" => cmd.args(["-c:a","libopus","-b:a","160k"]),
        "mkv" => cmd.args(["-c:a","flac"]),
        "avi" => cmd.args(["-c:a","pcm_s16le"]),
        _ => cmd.args(["-c:a","aac","-b:a","192k"]),
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clip(first: usize,last: usize)->AudioTrack {
        AudioTrack {name:"Test".into(),file_path:String::new(),start_frame:first,end_frame:last,
            sync_mode:Default::default(),waveform_peaks:vec![],gain:0.5,muted:false}
    }

    #[test]
    fn video_range_seeks_into_running_audio_and_delays_later_clips(){
        assert_eq!(portion(&clip(1,30),12,12,24),Some((Clip{start:0,samples:24000,gain:0.5},24000)));
        assert_eq!(portion(&clip(19,40),12,12,24),Some((Clip{start:12000,samples:12000,gain:0.5},0)));
        assert_eq!(portion(&clip(1,12),12,12,24),None);
        assert_eq!(portion(&clip(25,35),12,12,24),None);
        assert_eq!(active(&[clip(8,13),clip(14,15),clip(29,42)],12,12,24),2);
    }
    #[test]
    fn inclusive_timing_crops_and_rounds_once() {
        assert_eq!(window(&clip(13,90),24,24),Some(Clip {start:24000,samples:24000,gain:0.5}));
        for fps in [23,24,29,30,48,60,120] {
            let total: u64 = (1..=fps as usize)
                .map(|i|window(&clip(i,i),fps as usize,fps).unwrap().samples).sum();
            assert_eq!(total,48000);
        }
        assert_eq!(window(&clip(25,30),24,24),None);
        assert_eq!(window(&clip(8,7),24,24),None);
    }

    #[test]
    fn missing_audio_requires_a_choice_but_muted_tracks_are_skipped() {
        let mut t=clip(1,12);
        let mut cmd=Command::new("ffmpeg");
        assert!(configure(&mut cmd,std::slice::from_ref(&t),0,24,24,"mp4").is_err());
        t.muted=true;
        configure(&mut cmd,&[t],0,24,24,"mp4").unwrap();
        assert!(cmd.get_args().any(|a|a=="-an"));
    }

    #[test]
    fn explicit_maps_and_per_clip_gain_for_overlapping_audio() {
        let mut t=clip(2,5);
        t.file_path=std::env::current_exe().unwrap().to_string_lossy().to_string();
        let mut cmd=Command::new("ffmpeg");
        configure(&mut cmd,&[t.clone(),t],0,24,24,"webm").unwrap();
        let args: Vec<_>=cmd.get_args().map(|a|a.to_string_lossy()).collect();
        let graph=args.iter().find(|s|s.contains("amix")).unwrap();
        assert!(graph.contains("amix=inputs=2"));
        assert_eq!(graph.matches("volume=0.500000,adelay=2000S").count(),2);
        assert!(args.iter().any(|s|s=="libopus"));
    }
}
