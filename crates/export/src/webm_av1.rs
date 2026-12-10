//! WebM with AV1 video (`V_AV1`, CodecPrivate = the `av1C` record, per the AV1-in-Matroska
//! codec mapping) and Opus audio. Frames are rendered in parallel batches and encoded in order
//! (AV1 inter frames reference the previous frame); each batch becomes one Cluster whose
//! SimpleBlocks carry the key-frame flag only on AV1 key frames (the Cues-less layout of the
//! VP9 writer: players seek by scanning clusters).

use std::io::Write;

use effectcraft_project::Comp;
use effectcraft_project::render_queue::Channels;
use effectcraft_time::Tick;

use crate::encode::VideoEncoder;
use crate::pipeline::Stage;
use crate::webm::{Frame, OpusTrack, finish_segment, frame_ms, video_track, webm_head, write_cluster};
use crate::{Cx, Report, Result, State, batch_size, io, wants_audio};

pub(crate) async fn webm_av1(job: &Cx<'_>, comp: &Comp, w: u32, h: u32, st: &mut State<'_>) -> Result<Report> {
    let rate = job.settings.rate(comp);
    let codes = crate::encode::output_codes(&job.project.settings, job.output.channels);
    let mut venc = crate::hevc_av1::Av1::new(w, h, rate, job.output, codes)?;
    let with_audio = wants_audio(job);
    let (span_start, span_end) = job.settings.span(comp);
    let mut audio = OpusTrack::new(job, with_audio, span_start)?;
    let total = st.total;
    let frame_ms = |k: u64| frame_ms(rate, k);
    let duration_ms = frame_ms(total) as f64;

    let path = job.place(job.path, 1);
    // Each write is timed before its error is passed on: a failed export's line keeps the time.
    let mut file = job.timed(Stage::Write, || job.create(&path))?;
    let v = video_track("V_AV1", Some(&venc.av1c()), rate, w, h, false);
    let (head, size_pos, seg_start) = webm_head(duration_ms, &v, &audio);
    job.timed(Stage::Write, || file.write_all(&head).map_err(io))?;
    let mut seg_len = head.len() as u64 - seg_start;

    let mut audio_until = |until: Tick, blocks: &mut Vec<Frame>, finish: bool| {
        audio.until(job, until, finish, |ms, data| blocks.push(Frame { ms, track: 2, key: true, prev_ms: None, data, alpha: None }))
    };

    let batch = batch_size();
    let mut i = 0;
    let flush_blocks = |blocks: &mut Vec<Frame>, file: &mut crate::out::Out, seg_len: &mut u64| -> Result<()> {
        if !blocks.is_empty() {
            write_cluster(file, blocks, seg_len)?;
            blocks.clear();
        }
        Ok(())
    };
    let mut blocks = vec![];
    while i < total {
        let end = (i + batch).min(total);
        // RGB, or the alpha matte alone (Channels: Alpha); AV1 in WebM carries no alpha track.
        let channels = if job.output.channels == Channels::Alpha { Channels::Alpha } else { Channels::Rgb };
        let frames: Vec<Vec<u8>> = job.frames(comp, (i..end).collect(), |_, img| job.pixels(&img, comp, channels, w, h)).await;
        for (j, px) in frames.iter().enumerate() {
            let k = i + j as u64;
            for p in job.timed(Stage::Encode, || venc.encode(px, k))? {
                blocks.push(Frame { ms: frame_ms(k), track: 1, key: p.key, prev_ms: None, data: p.data, alpha: None });
            }
        }
        let t_end = if end >= total { span_end } else { job.settings.frame_time(comp, end) };
        job.timed_if(with_audio, Stage::Audio, || audio_until(t_end, &mut blocks, end >= total))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
        st.advance(end - i)?;
        i = end;
    }
    if total == 0 {
        job.timed_if(with_audio, Stage::Audio, || audio_until(span_end, &mut blocks, true))?;
        job.timed(Stage::Write, || flush_blocks(&mut blocks, &mut file, &mut seg_len))?;
    }
    let bytes = finish_segment(job, file, size_pos, seg_len)?;
    Ok(Report { path, frames: 0, width: w, height: h, seconds: 0.0, bytes, audio: with_audio, log: None, overflow: vec![], timing: Default::default() })
}
