//! Backend format policy, independent of what the MP4 session can carry.

use std::io;

use super::{Message, Mp4Request, invalid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    SvtAv1,
    LibAom,
    Kvazaar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Av1,
    Hevc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    Yuv420,
    Yuv422,
    Yuv444,
}

/// Preserve the original format requirements before mapping to any wire configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub codec: Codec,
    pub chroma: Chroma,
    pub bit_depth: u8,
    pub alpha: bool,
}

struct Capability {
    backend: Backend,
    name: &'static str,
    codec: Codec,
    depths: &'static [u8],
    chroma: &'static [Chroma],
}

const ONLY_420: &[Chroma] = &[Chroma::Yuv420];
// Preference order. Kvazaar has a compile-time bit depth. A bare name promises only 8-bit.
const CAPABILITIES: &[Capability] = &[
    Capability { backend: Backend::SvtAv1, name: "svt-av1", codec: Codec::Av1, depths: &[8, 10], chroma: ONLY_420 },
    Capability { backend: Backend::LibAom, name: "libaom", codec: Codec::Av1, depths: &[8, 10, 12], chroma: &[Chroma::Yuv420, Chroma::Yuv422, Chroma::Yuv444] },
    Capability { backend: Backend::Kvazaar, name: "kvazaar", codec: Codec::Hevc, depths: &[8], chroma: ONLY_420 },
    Capability { backend: Backend::Kvazaar, name: "kvazaar-10", codec: Codec::Hevc, depths: &[10], chroma: ONLY_420 },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    UnknownBackend,
    WrongCodec,
    UnsupportedDepth,
    UnsupportedChroma,
    LowerPriority,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub advertised: String,
    pub reason: Reason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub chosen: Backend,
    pub wire_name: &'static str,
    pub rejected: Vec<Rejection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    AlphaUnsupported,
    NoBackends,
    NoMatch(Vec<Rejection>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    request: Request,
    receipt: Receipt,
}

impl Plan {
    pub fn request(&self) -> Request {
        self.request
    }

    pub fn receipt(&self) -> &Receipt {
        &self.receipt
    }

    /// A wider-format backend plan must wait for a transport that represents that format.
    pub(super) fn open_mp4(&self, request: Mp4Request, slots: u8) -> io::Result<Message> {
        if self.receipt.chosen != request.backend {
            return Err(invalid("plan does not match the requested software backend"));
        }
        let config = request.config;
        config.validate()?;
        let format = Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: config.bit_depth, alpha: false };
        if self.request != format {
            return Err(invalid("MP4 Open requires matching 8-bit 4:2:0 AV1 without alpha"));
        }
        Ok(Message::Open { backend: self.receipt.wire_name.into(), config, slots })
    }
}

impl Mp4Request {
    /// Exclude other advertised backends before applying the usual preference order.
    pub(super) fn plan(self, advertised: &[String]) -> io::Result<Plan> {
        let cap = CAPABILITIES.iter().find(|cap| cap.backend == self.backend && cap.codec == Codec::Av1).ok_or_else(|| invalid("expected AV1 backend"))?;
        let format = Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: self.config.bit_depth, alpha: false };
        let name = advertised.iter().find(|name| *name == cap.name).ok_or_else(|| invalid("requested software AV1 backend was not advertised"))?;
        negotiate(format, std::slice::from_ref(name)).map_err(|_| invalid("unsupported software AV1 format"))
    }
}

/// Match exact Hello names. Advertisement order cannot change the selected implementation.
pub fn negotiate(request: Request, advertised_backends: &[String]) -> Result<Plan, Refusal> {
    if request.alpha {
        return Err(Refusal::AlphaUnsupported);
    }
    if advertised_backends.is_empty() {
        return Err(Refusal::NoBackends);
    }
    let mut rejected = Vec::new();
    let mut selected = None;
    for cap in CAPABILITIES {
        if !advertised_backends.iter().any(|name| name == cap.name) {
            continue;
        }
        let reason = if request.codec != cap.codec {
            Reason::WrongCodec
        } else if !cap.depths.contains(&request.bit_depth) {
            Reason::UnsupportedDepth
        } else if !cap.chroma.contains(&request.chroma) {
            Reason::UnsupportedChroma
        } else if selected.is_some() {
            Reason::LowerPriority
        } else {
            selected = Some(cap);
            continue;
        };
        rejected.push(Rejection { advertised: cap.name.into(), reason });
    }
    for name in advertised_backends {
        if !CAPABILITIES.iter().any(|cap| name == cap.name) {
            rejected.push(Rejection { advertised: name.clone(), reason: Reason::UnknownBackend });
        }
    }
    let Some(cap) = selected else { return Err(Refusal::NoMatch(rejected)) };
    Ok(Plan { request, receipt: Receipt { chosen: cap.backend, wire_name: cap.name, rejected } })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AV1: Request = Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: 10, alpha: false };

    #[test]
    fn preference_is_independent_of_advertisement_order() {
        let list = ["libaom".into(), "unknown".into(), "svt-av1".into(), "kvazaar-10".into()];
        let receipt = negotiate(AV1, &list).unwrap().receipt;
        assert_eq!(receipt.chosen, Backend::SvtAv1);
        assert_eq!(receipt.wire_name, "svt-av1");
        assert!(receipt.rejected.iter().any(|r| r.advertised == "libaom" && r.reason == Reason::LowerPriority));
        assert!(receipt.rejected.iter().any(|r| r.reason == Reason::UnknownBackend));
        assert!(receipt.rejected.iter().any(|r| r.reason == Reason::WrongCodec));
    }

    #[test]
    fn richer_av1_formats_route_intact_or_refuse() {
        let list = ["svt-av1".into(), "libaom".into()];
        for (request, reason) in [
            (Request { chroma: Chroma::Yuv422, ..AV1 }, Reason::UnsupportedChroma),
            (Request { chroma: Chroma::Yuv444, ..AV1 }, Reason::UnsupportedChroma),
            (Request { bit_depth: 12, ..AV1 }, Reason::UnsupportedDepth),
        ] {
            let rejected = vec![Rejection { advertised: "svt-av1".into(), reason }];
            assert_eq!(negotiate(request, &list[..1]), Err(Refusal::NoMatch(rejected.clone())));
            let plan = negotiate(request, &list).unwrap();
            assert_eq!(plan.request, request);
            assert_eq!(plan.receipt.chosen, Backend::LibAom);
            assert_eq!(plan.receipt.rejected, rejected);
        }
    }

    #[test]
    fn alpha_unknown_and_unsupported_depth_cannot_default_to_a_lossy_format() {
        let list = ["libaom".into(), "svt-av1".into(), "kvazaar".into()];
        assert_eq!(negotiate(Request { alpha: true, ..AV1 }, &list), Err(Refusal::AlphaUnsupported));
        assert!(matches!(negotiate(AV1, &["other".into()]), Err(Refusal::NoMatch(_))));
        assert!(negotiate(Request { bit_depth: 16, ..AV1 }, &list).is_err());
    }

    #[test]
    fn hevc_requires_the_matching_build() {
        let hevc = Request { codec: Codec::Hevc, ..AV1 };
        let list = ["svt-av1".into(), "libaom".into(), "kvazaar".into(), "kvazaar-10".into()];
        assert!(negotiate(hevc, &list[..3]).is_err());
        assert_eq!(negotiate(hevc, &list).unwrap().receipt.wire_name, "kvazaar-10");
        assert_eq!(negotiate(Request { bit_depth: 8, ..hevc }, &list).unwrap().receipt.wire_name, "kvazaar");
        assert!(negotiate(AV1, &list[2..]).is_err());
    }
}
