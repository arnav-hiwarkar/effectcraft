//! One native queue output with separately named, immediately usable proxies.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use effectcraft_engine::project::render_queue::OutputFormat;
use effectcraft_engine::{ExportJob, ExportResult, Exporter};
use effectcraft_export::frontier::{Cancellation, Event, Pass, ProxyLadder, Status, export_proxy_async};
use serde_json::{Value, json};

use super::{FileExporter, export_result};

/// The host keeps the complete receipt even when the queue must report
/// failure because only a proxy finished. Install once for a single output.
pub struct DeadlineExporter {
    paths: Vec<String>,
    budget: Duration,
    first: Duration,
    delivery: Duration,
    half_rate: bool,
    announce: fn(&Value),
    started: AtomicBool,
    receipt: OnceLock<Value>,
}

impl DeadlineExporter {
    pub fn new(paths: Vec<String>, budget: Duration, first: Duration, delivery: Duration, half_rate: bool, announce: fn(&Value)) -> Self {
        Self { paths, budget, first, delivery, half_rate, announce, started: AtomicBool::new(false), receipt: OnceLock::new() }
    }

    pub fn receipt(&self) -> Option<&Value> {
        self.receipt.get()
    }

    async fn run(&self, job: &ExportJob<'_>, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        if self.started.swap(true, Ordering::AcqRel) {
            return Err("deadline export requires one unsplit movie".into());
        }
        let exporter = FileExporter::default();
        let source = exporter.file_job(job, None, None);
        let comp = source.project.comp(source.comp).ok_or("missing deadline composition")?;
        let frames = source.settings.frame_count(comp);
        let rate = source.settings.rate(comp);
        let paths: Vec<_> = self.paths.iter().map(String::as_str).collect();
        let ladder = ProxyLadder { paths: &paths, first_estimate: self.first, half_rate_first: self.half_rate };
        let delivery = Pass { job: source, estimate: self.delivery };
        let mut publications = Vec::new();
        let mut notify = |event: Event<'_>| match event {
            Event::Progress { index, progress: p } => {
                // Queue progress belongs to the requested output. Still visit
                // pause and stop checkpoints throughout every proxy render.
                if index == paths.len() { progress(p.done, p.total) } else { progress(0, frames) }
            }
            Event::Published(movie) => {
                let report = &movie.report;
                let half = self.half_rate && movie.index == 0;
                let item = json!({
                    "index": movie.index, "proxy": movie.index < paths.len(), "path": report.path,
                    "width": report.width, "height": report.height, "frames": report.frames,
                    "fps": [rate.num, if half { rate.den * 2 } else { rate.den }],
                    "audio": report.audio, "bytes": report.bytes, "halfRate": half,
                    "cycleFrames": movie.cycle_frames,
                    "publishedSeconds": movie.elapsed.as_secs_f64(), "onTime": movie.elapsed < self.budget,
                });
                (self.announce)(&item);
                publications.push(item);
                true
            }
        };
        let mut result = export_proxy_async(ladder, delivery, self.budget, &Cancellation::default(), &mut notify).await;
        let status = match &result.status {
            Status::Delivered => "delivered",
            Status::Invalid { .. } => "invalid",
            Status::NotAdmitted { .. } => "notAdmitted",
            Status::Deadline => "deadline",
            Status::Failed(_) => "failed",
            Status::Cancelled => "cancelled",
        };
        let _ = self.receipt.set(json!({
            "status": status, "deliveryFulfilled": result.delivery_fulfilled(), "deadlineMissed": result.deadline_missed,
            "availableBeforeDeadline": result.available_before(self.budget).map(|p| p.report.path.as_str()),
            "budgetSeconds": self.budget.as_secs_f64(), "elapsedSeconds": result.elapsed.as_secs_f64(),
            "publications": publications,
        }));
        match result.status {
            Status::Delivered => result.published.pop().map(|p| export_result(p.report)).ok_or_else(|| "missing delivery receipt".into()),
            Status::Invalid { index, error } => Err(format!("invalid movie at level {index}: {error}")),
            Status::NotAdmitted { estimate, remaining } => {
                Err(format!("delivery incomplete, next movie needs an estimated {estimate:?} with {remaining:?} left"))
            }
            Status::Deadline => Err("deadline reached without an on-time delivery".into()),
            Status::Failed(error) => Err(error.to_string()),
            Status::Cancelled => Err(effectcraft_engine::render_queue::CANCELLED.into()),
        }
    }
}

impl Exporter for DeadlineExporter {
    fn formats(&self) -> Vec<OutputFormat> {
        effectcraft_export::available_formats().into_iter().filter(|format| format.is_movie()).collect()
    }

    fn export(&self, job: &ExportJob, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<ExportResult, String> {
        effectcraft_engine::render::passes::block_on(self.run(job, progress))
    }

    fn export_async<'a>(
        &'a self,
        job: &'a ExportJob<'a>,
        progress: &'a mut dyn FnMut(u64, u64) -> bool,
    ) -> effectcraft_engine::render_queue::LocalFuture<'a, Result<ExportResult, String>> {
        Box::pin(self.run(job, progress))
    }
}
