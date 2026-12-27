//! Picture transport is a property of this pipe. None of these declarations
//! describes the encoder's rate mode or the QP applied to a coded picture.
use super::picture::Retained;
use super::{Picture, Serialize, Value, json};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Refusal {
    NoRegionalReadback,
    TransportUnavailable,
    ImmutableAnchor,
    MissingPredecessor,
    SurfaceRequired,
}

impl Refusal {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::NoRegionalReadback => "the raw video pipe cannot apply or verify per-picture ROI or QP controls",
            Self::TransportUnavailable => "the selected provider does not accept this picture transport",
            Self::ImmutableAnchor => "held pictures require an unchanged surface",
            Self::MissingPredecessor => "this picture requires a previously accepted input",
            Self::SurfaceRequired => "a patch requires a surface source, including after a repeat",
        }
    }

    pub(super) fn reply(self, job: u64) -> Value {
        json!({"op":"error", "job":job, "code":"unsupported", "message":self.message(), "picture_refusal_v1":self})
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Feature {
    Supported,
    Refused { reason: Refusal },
}

impl Feature {
    fn refusal(self) -> Option<Refusal> {
        match self {
            Self::Supported => None,
            Self::Refused { reason } => Some(reason),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct PictureCapabilities {
    repeat_surface: Feature,
    planar_repeat: Feature,
    surface_patch: Feature,
    roi: Feature,
    qp_map: Feature,
    picture_qp: Feature,
}

impl PictureCapabilities {
    pub(super) fn new(api: &str, held: bool) -> Self {
        let extension = if held {
            Feature::Refused { reason: Refusal::ImmutableAnchor }
        } else if matches!(api, "amf" | "qsv") {
            Feature::Supported
        } else {
            Feature::Refused { reason: Refusal::TransportUnavailable }
        };
        let regional = Feature::Refused { reason: Refusal::NoRegionalReadback };
        Self {
            repeat_surface: Feature::Supported,
            planar_repeat: extension,
            surface_patch: extension,
            roi: regional,
            qp_map: regional,
            picture_qp: regional,
        }
    }

    pub(super) fn repeat_surface(self) -> bool {
        self.repeat_surface.refusal().is_none()
    }

    pub(super) fn repeat_refusal(self, source: Option<Retained>) -> Option<Refusal> {
        match source {
            Some(Retained::Surface) => self.repeat_surface.refusal(),
            Some(Retained::Planar) => self.planar_repeat.refusal(),
            None => Some(Refusal::MissingPredecessor),
        }
    }

    pub(super) fn patch_refusal(self, source: Option<Retained>) -> Option<Refusal> {
        self.surface_patch.refusal().or(match source {
            Some(Retained::Surface) => None,
            Some(Retained::Planar) => Some(Refusal::SurfaceRequired),
            None => Some(Refusal::MissingPredecessor),
        })
    }

    pub(super) fn opened(self, reply: &mut Value, picture: &mut Picture) {
        reply["picture_capabilities_v1"] = json!(self);
        picture.planar_repeat = self.planar_repeat.refusal().is_none();
        if picture.planar_repeat {
            reply["planar_repeat_v1"] = json!(true);
        }
        if self.surface_patch.refusal().is_none() {
            reply["surface_patch_v1"] = json!(true);
        }
    }
}
