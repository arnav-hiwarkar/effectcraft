//! Per-export hints for an opt-in VBR experiment. No rendering, file
//! inspection, device cache or environment mutation during classification.
use effectcraft_helper_host::video::wire::ErrorCode;
use effectcraft_project::render_queue::RenderSettings;
use effectcraft_project::{Comp, FootageKind, ItemKind, LayerSource, Project};

#[cfg(target_os = "linux")]
use super::software;
use super::{
    AtomicBool, Duration, ExportJob, HardwareCodec, HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo, Instant, VideoAdapter, VideoError,
    VideoHelperEncoder,
};

#[derive(Clone, Copy)]
pub(super) enum Launch {
    Ordinary,
    Auto(Selection),
    Tail(u64),
}

impl Launch {
    pub fn choose(adapter: &VideoAdapter, r: &HardwareRequest, scene: Scene, hint: &dyn Fn(Duration) -> u64, by: Instant) -> Result<Self, HardwareRefusal> {
        if adapter.nvenc_auto {
            return scene.select(r).map(Self::Auto);
        }
        if !adapter.nvenc_tail {
            return Ok(Self::Ordinary);
        }
        if r.quality.is_some()
            || r.keyint < 2
            || !(2..=u64::from(u32::MAX)).contains(&r.frames)
            || !matches!((r.codec, r.bit_depth), (HardwareCodec::H264, 8) | (HardwareCodec::Hevc, 8 | 10))
        {
            return Err(HardwareRefusal::Declined("NVENC end hold needs H.264 or HEVC bitrate with a predicted picture".into()));
        }
        let held = hint(by.saturating_duration_since(Instant::now()));
        if !(2..=r.frames.min(600)).contains(&held) || Instant::now() >= by {
            return Err(HardwareRefusal::Declined("NVENC could not establish a static end within the startup budget".into()));
        }
        Ok(Self::Tail(held))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scene {
    Unknown,
    Flat,
    Detail,
    Graphics,
    Footage,
    Overlay,
}

impl Scene {
    fn classify(project: &Project, comp: &Comp, settings: &RenderSettings) -> Self {
        let (start, end) = settings.span(comp);
        let mut detail = false;
        let mut motion = false;
        let mut footage = false;
        for layer in &comp.layers {
            let switches = &layer.switches;
            if !switches.video || layer.out_point <= start || layer.in_point >= end {
                continue;
            }
            // Avoid predicting visibility under nested or overridden switches
            // and motion due to effects whose sources can vary independently.
            if switches.solo
                || switches.guide
                || switches.three_d
                || switches.adjustment
                || layer.parent.is_some()
                || layer.track_matte.is_some()
                || (switches.effects && layer.props.group("effects").is_some_and(|g| !g.children.is_empty()))
            {
                return Self::Unknown;
            }
            let detailed = match &layer.source {
                LayerSource::Text | LayerSource::Shape => true,
                LayerSource::Solid { .. } => false,
                LayerSource::Footage { item } => {
                    let Some(source) = project.item(*item).filter(|s| s.proxy.is_none()) else { return Self::Unknown };
                    let ItemKind::Footage(f) = &source.kind else { return Self::Unknown };
                    if !f.has_video {
                        continue;
                    }
                    match f.kind {
                        FootageKind::Video | FootageKind::Sequence => {
                            footage = true;
                            false
                        }
                        FootageKind::Still => true,
                        _ => return Self::Unknown,
                    }
                }
                LayerSource::Null => continue,
                _ => return Self::Unknown,
            };
            let changing = layer.in_point > start || layer.out_point < end || layer.props.any_animated();
            motion |= changing;
            detail |= detailed && !changing;
        }
        match (detail, motion, footage) {
            (true, false, false) => Self::Detail,
            (true, _, _) => Self::Overlay,
            (_, _, true) => Self::Footage,
            (_, true, _) => Self::Graphics,
            _ => Self::Flat,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Unknown => "uncertain",
            Self::Flat => "flat",
            Self::Detail => "persistent detail",
            Self::Graphics => "changing graphics",
            Self::Footage => "footage",
            Self::Overlay => "persistent detail with motion",
        }
    }

    pub(super) fn select(self, r: &HardwareRequest) -> Result<Selection, HardwareRefusal> {
        if r.quality.is_some() || r.keyint < 7 || r.frames == 0 || !(1..=500_000).contains(&r.bitrate_kbps) {
            return Err(HardwareRefusal::Declined("scene tuning needs bitrate control and a key interval of at least seven".into()));
        }
        // Stay at depth two for large raw surfaces. This is an allocation
        // heuristic, not a free VRAM measurement. Cap probe picture count at
        // one quarter of movie pictures before trying multiple sessions.
        let pixels = u64::from(r.width) * u64::from(r.height);
        let sample_bytes = if r.bit_depth == 10 { 2 } else { 1 };
        let large = pixels >= (3840 * 2160) / sample_bytes;
        let (trial, sessions) = match self {
            Self::Unknown | Self::Flat => ("control", 1),
            Self::Detail => ("temporal", 4),
            Self::Graphics => ("lookahead", 8),
            Self::Footage if !large => ("lookahead3", 8),
            Self::Footage => ("lookahead", 8),
            Self::Overlay => ("temporal-lookahead", 10),
        };
        let short = sessions > 1 && r.frames < sessions * 15 * 4;
        Ok(Selection { scene: self, trial: if short { "control" } else { trial }, short, declined: None })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Selection {
    scene: Scene,
    pub trial: &'static str,
    short: bool,
    declined: Option<&'static str>,
}

impl Selection {
    // A stopped bridge may also return Unsupported for a mismatched
    // receipt. Never downgrade that error or retry an uncertain failure.
    pub fn retry(self, problem: &VideoError, running: bool) -> Option<Self> {
        let unsupported = matches!(problem, VideoError::CachedUnsupported | VideoError::Job { code: ErrorCode::Unsupported, .. });
        (running && unsupported && self.trial != "control").then_some(Self { declined: Some(self.trial), trial: "control", ..self })
    }

    pub fn describe(self) -> String {
        if let Some(declined) = self.declined {
            return format!(", scene estimate {}, {declined} refused, fresh control session accepted", self.scene.label());
        }
        let guard = if self.short { ", short job" } else { "" };
        format!(", scene estimate {}{guard}, {} selected from composition metadata", self.scene.label(), self.trial)
    }
}

// Bind hints to the queue item. Never put a last-seen scene on the shared
// encoder, which can serve concurrent exports with different compositions.
pub(super) struct Movie<'a> {
    encoder: &'a VideoHelperEncoder,
    scene: Scene,
    graphics: bool,
}

impl<'a> Movie<'a> {
    pub fn new(encoder: &'a VideoHelperEncoder, job: &ExportJob, _auto_screen: bool) -> Self {
        // A libaom-only automatic recipe never needs the NVENC property walk.
        let scene = if encoder.adapters.iter().any(|adapter| adapter.nvenc_auto) {
            job.project.comp(job.item.comp).map_or(Scene::Unknown, |c| Scene::classify(job.project, c, &job.item.settings))
        } else {
            Scene::Unknown
        };
        #[cfg(target_os = "linux")]
        let graphics = _auto_screen && job.project.comp(job.item.comp).is_some_and(|c| software::graphics(c, &job.item.settings));
        #[cfg(not(target_os = "linux"))]
        let graphics = false;
        Self { encoder, scene, graphics }
    }
}

impl HardwareVideo for Movie<'_> {
    fn requires_hardware_api(&self) -> bool {
        self.encoder.requires_hardware_api()
    }

    fn accepts_odd_av1(&self) -> bool {
        self.encoder.accepts_odd_av1()
    }

    fn fallback_history(&self) -> bool {
        self.encoder.fallback_history()
    }

    fn open<'a>(&'a self, r: &HardwareRequest, stop: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_hold_hint(r, stop, &|_| false)
    }

    fn open_with_hold_hint<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_picture_hints(r, stop, one_picture, &|_| 0)
    }

    fn open_with_picture_hints<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
        tail: &dyn Fn(Duration) -> u64,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.open_with_scene_hints(r, stop, one_picture, tail, &|| false)
    }

    fn open_with_scene_hints<'a>(
        &'a self,
        r: &HardwareRequest,
        stop: Option<&'a AtomicBool>,
        one_picture: &dyn Fn(Duration) -> bool,
        tail: &dyn Fn(Duration) -> u64,
        screen_graphics: &dyn Fn() -> bool,
    ) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
        self.encoder.open_scene(r, stop, super::SceneHints::new(self.scene, self.graphics, one_picture, tail, screen_graphics))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::build;
    use effectcraft_time::{FrameRate, Tick};

    #[test]
    fn only_persistent_detail_with_visible_changes_selects_the_joint_trial() {
        let mut project = Project::default();
        let mut comp = Comp::new(1920, 1080, FrameRate::FPS_29_97, Tick::from_seconds_f64(60.0));
        let settings = RenderSettings::default();
        assert_eq!(Scene::classify(&project, &comp, &settings), Scene::Flat);
        let title = build::layer(&mut project, &comp, "Title", LayerSource::Text, (1920, 1080), None);
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Shape, (1920, 1080), None);
        card.in_point = Tick::from_seconds_f64(2.0);
        card.switches.video = false;
        comp.layers.push(title);
        comp.layers.push(card);
        let classify = |c: &Comp| Scene::classify(&project, c, &settings);
        assert_eq!(classify(&comp), Scene::Detail);
        comp.layers[1].switches.video = true;
        assert_eq!(classify(&comp), Scene::Overlay);
        comp.layers[0].switches.video = false;
        assert_eq!(classify(&comp), Scene::Graphics);
        comp.layers[1].switches.three_d = true;
        assert_eq!(classify(&comp), Scene::Unknown);
    }

    #[test]
    fn only_a_clean_unsupported_trial_can_retry_once() {
        let selection = Selection { scene: Scene::Detail, trial: "temporal", short: false, declined: None };
        let refused = VideoError::Job { code: ErrorCode::Unsupported, message: String::new() };
        for error in [refused, VideoError::CachedUnsupported] {
            let retry = selection.retry(&error, true).unwrap();
            assert_eq!(retry.trial, "control");
            assert!(retry.describe().contains(selection.trial));
            assert!(retry.retry(&error, true).is_none());
            assert!(selection.retry(&error, false).is_none());
        }
        for error in
            [VideoError::Stopped, VideoError::DeviceBlocked, VideoError::CachedTimeout, VideoError::Job { code: ErrorCode::Encoder, message: String::new() }]
        {
            assert!(selection.retry(&error, true).is_none());
        }
    }

    #[test]
    fn short_jobs_avoid_repeated_sessions_and_large_footage_limits_depth() {
        let r = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 10,
            quality: None,
            frames: 1800,
            width: 1920,
            height: 1080,
            rate: [30, 1],
            bitrate_kbps: 8000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let path = std::env::current_exe().unwrap();
        let adapter = format!("nvenc-tail-probe={}", path.display()).parse::<VideoAdapter>().unwrap();
        let by = Instant::now() + Duration::from_secs(60);
        let request = HardwareRequest { frames: 300, ..r };
        let plan = |held| Launch::choose(&adapter, &request, Scene::Unknown, &|_| held, by);
        assert!(matches!(plan(282), Ok(Launch::Tail(282))));
        assert!(plan(1).is_err() && plan(301).is_err());
        let quality = HardwareRequest { quality: Some(70), ..request };
        assert!(Launch::choose(&adapter, &quality, Scene::Unknown, &|_| panic!("quality must decline before the scan"), by).is_err());
        let short = HardwareRequest { frames: 30, ..r };
        for class in [Scene::Detail, Scene::Graphics, Scene::Footage, Scene::Overlay] {
            assert_eq!(class.select(&short).unwrap().trial, "control");
            assert_ne!(class.select(&r).unwrap().trial, "control");
        }
        let large = HardwareRequest { width: 3840, height: 2160, ..r };
        assert_eq!(Scene::Footage.select(&r).unwrap().trial, "lookahead3");
        assert_eq!(Scene::Footage.select(&large).unwrap().trial, "lookahead");
        assert_eq!(Scene::Overlay.select(&large).unwrap().trial, "temporal-lookahead");
        assert!(Scene::Detail.select(&HardwareRequest { keyint: 6, ..r }).is_err());
        assert!(Scene::Footage.select(&HardwareRequest { quality: Some(70), ..r }).is_err());
    }
}
