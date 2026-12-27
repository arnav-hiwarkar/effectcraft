//! An edited AVC movie needs a new encoder from frame zero. Reuse only
//! the pictures fed to it, in a cache domain disjoint from every stream.

use std::collections::HashMap;
use std::sync::Arc;

use effectcraft_project::render_queue::{Channels, FieldRender, OutputFormat};
use effectcraft_project::{BitDepth, ItemKind, LayerSource};
use effectcraft_raster::yuv::{Frame420, Planes, Yuv420};
use effectcraft_render::disk_cache::EntryFiles;
use rayon::prelude::*;
use web_time::Instant;

use super::{EncodedPacket, EncodedUnit, FrameKeys, JobRenderer, Ordering, ReadFiles, Stream, StreamKeys, hash, lock, try_keep};
use crate::encode::{Input, Pixels};
use crate::pipeline::{Held, Stage};

pub(crate) struct Inputs<'s, 'c, 'a> {
    stream: &'s Stream<'c, 'a>,
    keys: &'s FrameKeys,
    size: (u32, u32),
    bytes: usize,
    floor: u64,
}

impl<'c, 'a> Stream<'c, 'a> {
    pub(crate) fn revision_inputs(&self, input: Input, (channels, w, h): (Channels, u32, u32)) -> Option<Inputs<'_, 'c, 'a>> {
        let cx = self.cx;
        if !self.whole
            || cx.output.format != OutputFormat::H264
            || !crate::switch::Exact::RevisionInputs.on()
            || self.kept.idle.is_some()
            || cx.options.staged_timeline
            || cx.options.fragmented_mp4.is_some()
            || cx.choice()?.renderer != JobRenderer::Cpu
            || cx.settings.field_render != FieldRender::Off
            || cx.project.settings.bit_depth != BitDepth::Bpc8
            || channels != Channels::Rgb
            || !matches!(input, Input::Yuv420(to) if to == Yuv420::default())
            || !self.history_fits()
            || cx.project.item(cx.job.comp)?.proxy.is_some()
            || self.comp.essential.is_some()
        {
            return None;
        }
        // Only a closed generated graph may recreate a known-empty read log.
        // A proxy or even an inactive external layer declines the entire job.
        for layer in &self.comp.layers {
            match layer.source {
                LayerSource::Solid { item } => {
                    let source = cx.project.item(item)?;
                    if source.proxy.is_some() || !matches!(source.kind, ItemKind::Solid(_)) {
                        return None;
                    }
                }
                LayerSource::Shape | LayerSource::Null | LayerSource::Camera | LayerSource::Light { .. } => {}
                _ => return None,
            }
        }
        let luma = (w as usize).checked_mul(h as usize)?;
        let chroma = (w.div_ceil(2) as usize).checked_mul(h.div_ceil(2) as usize)?;
        let bytes = luma.checked_add(chroma.checked_mul(2)?)?;
        if bytes == 0 || bytes > cx.options.cache_budget.unwrap_or(usize::MAX).min(16 << 20) {
            return None;
        }
        let on = JobRenderer::Cpu;
        let keys = self.keys.get_or_init(|| StreamKeys { on, frames: self.frame_keys(on), actions: None, recurring_files: false });
        if keys.on != JobRenderer::Cpu || !keys.frames.stable_inputs() {
            return None;
        }
        // Share the job's existing write quota. Reserve at least three
        // quarters for the complete history, even on a very large cache.
        let room = self.kept.room.load(Ordering::Relaxed);
        let floor = room - (room / 4).min(256 << 20);
        Some(Inputs { stream: self, keys: &keys.frames, size: (w, h), bytes, floor })
    }
}

impl Inputs<'_, '_, '_> {
    fn key(&self, k: u64) -> Option<u128> {
        let frame = self.stream.frame_key(self.keys, JobRenderer::Cpu, k)?;
        Some(hash(|h| {
            h.write(b"export/avc-cpu-input-420-8/v1");
            h.write(&self.stream.key.to_le_bytes());
            h.write_u64(u64::from(self.size.0));
            h.write_u64(u64::from(self.size.1));
            h.write(&frame.to_le_bytes());
        }))
    }

    // Three separately sized records let the sealed reader allocate the
    // final planes directly. No concatenation or full-frame split copy.
    fn read(&self, key: u128) -> Option<Arc<Pixels>> {
        let kept = self.stream.kept;
        let len = kept.cache.encoded_bytes(key)?;
        if len > self.bytes as u64 + 128 || lock(&kept.done).contains(&key) {
            return None;
        }
        let (unit, sources) = kept.cache.get_encoded_with_sources(key, len, 3, self.bytes)?;
        let [y, u, v]: [EncodedPacket; 3] = unit.packets.try_into().ok()?;
        if !sources.matches_files(&EntryFiles::default())
            || [&y, &u, &v].into_iter().enumerate().any(|(i, p)| !p.key || p.offset != 0 || p.after != i as u32 + 1)
        {
            return None;
        }
        let planes = Planes { y: y.data, u: u.data, v: v.data };
        if !planes.fits(self.size.0, self.size.1) {
            return None;
        }
        lock(&kept.segments).retain(sources)?;
        Some(Arc::new(Pixels::Yuv420(Yuv420::default(), Frame420::Bits8(planes))))
    }

    fn save(&self, k: u64, key: u128, picture: &Pixels) {
        let kept = self.stream.kept;
        let cost = self.bytes as u64 + 128;
        let Pixels::Yuv420(to, Frame420::Bits8(p)) = picture else { return };
        if *to != Yuv420::default()
            || !p.fits(self.size.0, self.size.1)
            || kept.room.load(Ordering::Relaxed) < self.floor + cost
            || !kept.cache.accepts_writes()
            || !kept.self_contained(k)
        {
            return;
        }
        try_keep(&kept.room, &kept.done, key, cost, || {
            if !kept.cache.spare_encoded_room(self.bytes) {
                return false;
            }
            let packet = |data: &[u8], after| EncodedPacket { data: data.to_vec(), key: true, offset: 0, after };
            let unit = EncodedUnit { packets: vec![packet(&p.y, 1), packet(&p.u, 2), packet(&p.v, 3)] };
            kept.cache.put_encoded_with_limit(key, unit, &ReadFiles::default(), kept.cache.drop_generation(), kept.started, cost)
        });
    }

    pub(crate) async fn batch(&self, ks: &[u64], held: &Held<Pixels>) -> Option<Vec<Arc<Pixels>>> {
        let cx = self.stream.cx;
        let kept = self.stream.kept;
        if ks.is_empty() || !cx.sound() || cx.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return None;
        }
        // Batch-local aliases share the same planes. Render sparse misses
        // together, just like a sequence skipping existing destinations.
        let (keys, hits, missing) = cx.timed(Stage::Render, || {
            let keys: Vec<_> = ks.par_iter().map(|&k| self.key(k)).collect();
            let mut hits = HashMap::new();
            let mut missing = Vec::new();
            for (&k, key) in ks.iter().zip(&keys) {
                if key.is_none_or(|key| hits.entry(key).or_insert_with(|| self.read(key)).is_none()) {
                    missing.push(k);
                }
            }
            (keys, hits, missing)
        });
        let count = missing.len();
        let start = Instant::now();
        let fresh = if missing.is_empty() {
            Vec::new()
        } else {
            let (w, h) = self.size;
            cx.movie_frames(self.stream.comp, missing, held, (Channels::Rgb, w, h), Input::Yuv420(Yuv420::default())).await
        };
        if fresh.len() != count {
            return None;
        }
        let make_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
        cx.timed(Stage::Render, || {
            let save = count > 0
                && cx.sound()
                && kept.cache.pays_off(self.bytes, make_us / count as u64)
                && cx.free_memory().is_none_or(|free| self.bytes as u64 <= free / 4);
            let mut fresh = fresh.into_iter();
            let mut out = Vec::with_capacity(ks.len());
            for (&k, key) in ks.iter().zip(keys) {
                if let Some(picture) = key.and_then(|key| hits.get(&key)?.as_ref()) {
                    kept.note(k, ReadFiles::default());
                    out.push(Arc::clone(picture));
                } else {
                    let picture = fresh.next()?;
                    if let Some(key) = key.filter(|_| save) {
                        self.save(k, key, &picture);
                    }
                    out.push(picture);
                }
            }
            kept.input_hits.fetch_add((ks.len() - count) as u64, Ordering::Relaxed);
            Some(out)
        })
    }
}
