//! AV1 samples and configurations of an external encoder. Nothing in them is trusted: the sequence
//! header must describe the picture that was asked for, and every sample must be one shown picture.

pub(super) mod geometry;

use craft_media::isobmff::Av1Config;
use craft_video::av1::decode::SequenceHeader;

use super::HardwareRequest;

const SEQUENCE: u8 = 1;

/// The next unit of `rest` as (type, payload). MP4 samples hold units with a size field only.
pub(crate) fn next<'a>(rest: &mut &'a [u8]) -> Result<(u8, &'a [u8]), &'static str> {
    const CUT: &str = "it ends inside a unit";
    let take = |rest: &mut &'a [u8]| {
        let (&byte, tail) = rest.split_first().ok_or(CUT)?;
        *rest = tail;
        Ok::<u8, &'static str>(byte)
    };
    let header = take(rest)?;
    if header & 0x83 != 2 {
        return Err("it has a broken unit header, or a unit without a size");
    }
    if header & 4 != 0 && take(rest)? & 0x1f != 0 {
        return Err("it has a unit of another spatial layer");
    }
    let mut len = 0u64;
    for shift in (0..=28).step_by(7) {
        let byte = take(rest)?;
        len |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            let (payload, tail) = usize::try_from(len).ok().and_then(|n| rest.split_at_checked(n)).ok_or(CUT)?;
            *rest = tail;
            return Ok((header >> 3 & 15, payload));
        }
    }
    Err("it has a unit of an impossible size")
}

/// Whether `sample`, which must be one shown picture, is a clean start for decoding.
pub(super) fn picture(sample: &[u8]) -> Result<bool, String> {
    let mut rest = sample;
    let (mut sequence, mut key, mut tiles) = (false, None, false);
    while !rest.is_empty() {
        let (kind, payload) = next(&mut rest)?;
        match kind {
            SEQUENCE if !sequence && key.is_none() => sequence = true,
            // A frame header, alone or with its tiles. (show_existing_frame, frame_type, show_frame)
            3 | 6 if key.is_none() => {
                key = Some(match payload.first().map(|b| b >> 4) {
                    Some(0b0001) if sequence => true,
                    Some(0b0001) => return Err("its key frame has no sequence header".into()),
                    Some(0b0011) => false,
                    _ => return Err("it has a hidden, repeated or intra-only frame".into()),
                });
                tiles = kind == 6;
            }
            4 if key.is_some() => tiles = true,
            // (metadata and padding)
            5 | 15 => {}
            2 => return Err("it has a temporal delimiter".into()),
            _ => return Err(format!("it has a unit of type {kind} where none is allowed")),
        }
    }
    match key {
        Some(key) if tiles => Ok(key),
        _ => Err("it holds no whole picture".into()),
    }
}

impl HardwareRequest {
    /// Validate an entire quality-mode AV1 shot in isolation. Never carry
    /// repeat slots across a cut. The bitrate validator remains strict.
    pub fn offline_shot_entry(&self, config: &[u8], packets: &[super::HardwarePacket]) -> Result<super::SampleEntry, String> {
        if self.offline_av1_crf().is_none()
            || self.rate.contains(&0)
            || self.frames != packets.len() as u64
            || self.frames > u64::from(self.keyint)
            || self.keyint > 100_000
            || self.frames * u64::from(self.rate[1]) < u64::from(self.rate[0])
        {
            return Err("expected one complete offline AV1 group of at least one second".into());
        }
        let first = packets.first().ok_or("missing offline AV1 key")?;
        let mut state = ReorderedAv1::start(self, &first.data)?;
        for (index, packet) in packets.iter().enumerate() {
            let at = index as i64 * i64::from(self.rate[1]);
            if packet.pts != at || packet.dts != at || packet.key != (index == 0) {
                return Err("invalid local clock or key map in offline AV1 group".into());
            }
            if index != 0 {
                state.push(&packet.data)?;
            }
        }
        if state.trial_config()? != config {
            return Err("offline AV1 shot configuration mismatch".into());
        }
        let (mut entry, _) = self.configuration(config, 0, false)?;
        super::tag_nclx_limited(&mut entry, super::Codes { primaries: self.primaries, transfer: self.transfer, matrix: self.matrix });
        Ok(entry)
    }
}

/// Explicit offline AV1 admission only. A repeat carries a slot index,
/// never a standalone frame type. Existing providers still call `picture`.
pub struct ReorderedAv1 {
    request: HardwareRequest,
    geometry: geometry::Geometry,
    sequence: Vec<u8>,
    config: Vec<u8>,
    hidden: u8,
    count: u64,
    frames: u64,
    keyint: u64,
}

impl ReorderedAv1 {
    /// Start at a clean key, then call `push` on every remaining MP4 sample
    /// in temporal-unit order. Keep all results provisional until `finish`.
    pub fn start(request: &HardwareRequest, first: &[u8]) -> Result<Self, String> {
        if request.codec != super::HardwareCodec::Av1 || request.frames < 33 || request.keyint < 33 || !picture(first)? {
            return Err("reordered trial needs a clean key and two complete 16-frame groups".into());
        }
        let entry = configuration(first, request, false)?;
        let geometry = geometry::Geometry::new(&entry.config_obus, (request.width, request.height), 8)?;
        let mut state = Self {
            request: *request,
            config: entry.to_bytes(),
            sequence: entry.config_obus,
            geometry,
            hidden: 0,
            count: 0,
            frames: request.frames,
            keyint: request.keyint.into(),
        };
        state.push(first)?;
        Ok(state)
    }

    pub fn push(&mut self, sample: &[u8]) -> Result<bool, String> {
        if self.count >= self.frames {
            return Err("extra reordered AV1 sample".into());
        }
        validate(&self.sequence, sample)?;
        let mut hidden = self.hidden;
        let key = reordered_picture(sample, &self.geometry, &mut hidden)?;
        if key != self.count.is_multiple_of(self.keyint) {
            return Err("unexpected reordered AV1 sync position".into());
        }
        self.hidden = hidden;
        self.count += 1;
        Ok(key)
    }

    /// Keep the verified state for the eventual hand-off to Export.
    pub fn trial_config(&self) -> Result<&[u8], String> {
        if !self.complete() {
            return Err("incomplete reordered AV1 trial".into());
        }
        Ok(&self.config)
    }

    pub(super) fn admit(&mut self, movie: &HardwareRequest, crf: u8, config: &[u8]) -> Result<(), String> {
        if movie.offline_av1_crf() != Some(crf) || self.request != movie.reordered_av1_trial()? || self.count != self.frames || config != self.config {
            return Err("offline AV1 trial does not match movie, quality or configuration".into());
        }
        self.hidden = 0;
        self.count = 0;
        self.frames = movie.frames;
        self.keyint = movie.keyint.into();
        self.request = *movie;
        Ok(())
    }

    pub(super) fn complete(&self) -> bool {
        self.count == self.frames
    }

    /// Return the AV1 configuration record only after the expected count.
    pub fn finish(self) -> Result<Vec<u8>, String> {
        if self.count != self.frames {
            return Err("incomplete reordered AV1 stream".into());
        }
        Ok(self.config)
    }
}

fn reordered_picture(mut rest: &[u8], geometry: &geometry::Geometry, hidden: &mut u8) -> Result<bool, String> {
    let mut sequence = false;
    let mut coded = false;
    let mut shown = None;
    let mut separate = false;
    let mut tiles = false;
    while !rest.is_empty() {
        let (kind, payload) = next(&mut rest)?;
        match kind {
            SEQUENCE if !sequence && !coded && shown.is_none() => sequence = true,
            3 | 6 if shown.is_none() && !payload.is_empty() => {
                if separate && !tiles {
                    return Err("missing AV1 tiles before next frame".into());
                }
                let repeat = payload[0] & 128 != 0;
                shown = match payload[0] >> 4 {
                    1 if sequence && !coded => Some(true),
                    2 => None,
                    3 => Some(false),
                    _ if repeat && kind == 3 => Some(false),
                    _ => return Err("invalid reordered AV1 picture type or missing key sequence".into()),
                };
                geometry.reordered_frame(payload, hidden)?;
                coded = true;
                separate = kind == 3 && !repeat;
                tiles = false;
            }
            4 if separate && !payload.is_empty() => tiles = true,
            5 if !payload.is_empty() => {}
            15 => {}
            _ => return Err("unexpected AV1 unit or multiple displayed frames".into()),
        }
    }
    if separate && !tiles {
        return Err("missing AV1 tile group".into());
    }
    shown.ok_or_else(|| "no displayed AV1 frame".into())
}

/// AFGS1 can add grain independently of the native AV1 sequence flag.
/// No external recipe requests this second model. Match only the registered
/// T.35 payload and its enable bit, including padded AV1 leb128 types.
fn check_grain_metadata(payload: &[u8]) -> Result<(), String> {
    let mut kind = 0u64;
    for (index, &byte) in payload.iter().take(8).enumerate() {
        kind |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            if kind == 4
                && let Some(model) = payload[index + 1..].strip_prefix(&[0xb5, 0x58, 0x90, 0x01])
                && model.first().is_none_or(|flags| flags & 0x80 != 0)
            {
                return Err("unexpected AFGS1 film grain metadata".into());
            }
            return Ok(());
        }
    }
    Err("invalid AV1 metadata type".into())
}

/// Check metadata even after the sequence header and on inter pictures.
fn sequence_unit(sample: &[u8]) -> Result<Option<&[u8]>, String> {
    let mut rest = sample;
    let mut sequence = None;
    while !rest.is_empty() {
        let before = rest;
        match next(&mut rest)? {
            (SEQUENCE, _) if sequence.is_none() => sequence = Some(&before[..before.len() - rest.len()]),
            (SEQUENCE, _) => return Err("multiple AV1 sequence headers".into()),
            (5, payload) => check_grain_metadata(payload)?,
            _ => {}
        }
    }
    Ok(sequence)
}

/// The `av1C` record for the movie that starts with `sample`, if its sequence header is what `r`
/// asks for.
pub(super) fn configuration(sample: &[u8], r: &HardwareRequest, grain: bool) -> Result<Av1Config, String> {
    configured(sample, r, grain, 8)
}

pub(super) fn configured(sample: &[u8], r: &HardwareRequest, grain: bool, denom: u8) -> Result<Av1Config, String> {
    let unit = sequence_unit(sample)?.ok_or("it has no sequence header")?;
    let (_, payload) = next(&mut &unit[..])?;
    let s = SequenceHeader::parse(payload).map_err(|e| e.to_string())?;
    // The tier bit is found by its place, which optional timing fields would move.
    if s.profile != 0 || s.still_picture || s.reduced_still_picture_header || s.timing_info_present {
        return Err("it is not a plain Main profile movie".into());
    }
    if (s.max_frame_width, s.max_frame_height) != (r.width, r.height) {
        return Err(format!("{}×{} where {}×{} was asked for", s.max_frame_width, s.max_frame_height, r.width, r.height));
    }
    if s.enable_superres != (denom != 8) {
        return Err("AV1 super-resolution signaling differs from the recipe".into());
    }
    if denom != 8 {
        if grain || r.codec != super::HardwareCodec::Av1 || r.bit_depth != 8 || r.quality.is_some() || (r.primaries, r.transfer, r.matrix) != (1, 1, 1) {
            return Err("fixed super-resolution requires 8-bit Rec. 709 AV1 at a requested bitrate without grain".into());
        }
        geometry::coded_width(r.width, denom)?;
    }
    let c = &s.color;
    if c.bit_depth != r.bit_depth || c.mono_chrome || (c.subsampling_x, c.subsampling_y) != (1, 1) {
        return Err(format!("{}-bit where {}-bit 4:2:0 was asked for", c.bit_depth, r.bit_depth));
    }
    let codes = [(c.color_primaries, r.primaries), (c.transfer_characteristics, r.transfer), (c.matrix_coefficients, r.matrix)];
    // (2: unspecified, and the container says it)
    if c.color_range || codes.into_iter().any(|(got, wanted)| got != 2 && got != wanted) {
        return Err("the stream contradicts the requested colour or range".into());
    }
    if grain
        && (r.codec != super::HardwareCodec::Av1
            || r.bit_depth != 8
            || r.quality.is_some()
            || !(50..=100_000).contains(&r.bitrate_kbps)
            || !(1..=100_000).contains(&r.keyint)
            || (r.primaries, r.transfer, r.matrix) != (1, 1, 1))
    {
        return Err("film grain requires 8-bit Rec. 709 AV1 at 50..100000 kbps and a key interval of 1..100000".into());
    }
    if s.film_grain_params_present != grain {
        return Err(if grain { "missing requested AV1 film grain signaling" } else { "it adds film grain" }.into());
    }
    let level = s.seq_level_idx[0];
    Ok(Av1Config {
        seq_profile: 0,
        seq_level_idx_0: level,
        // After profile 3, still 1, reduced 1, timing 1, delay 1, points 5, idc 12 and level 5 bits.
        seq_tier_0: level > 7 && payload.get(3).is_some_and(|b| b & 0b100 != 0),
        high_bitdepth: r.bit_depth > 8,
        twelve_bit: false,
        monochrome: false,
        chroma_subsampling_x: true,
        chroma_subsampling_y: true,
        chroma_sample_position: c.chroma_sample_position & 3,
        initial_presentation_delay_minus_one: None,
        config_obus: unit.to_vec(),
    })
}

/// A key frame that brings a sequence header must bring the one the movie was opened with.
pub(super) fn validate(sequence: &[u8], sample: &[u8]) -> Result<(), String> {
    match sequence_unit(sample)? {
        Some(unit) if unit != sequence => Err("its sequence header changed".into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use craft_video::av1;

    use super::super::HardwareCodec;
    use super::*;

    pub(super) fn request(width: u32, height: u32) -> HardwareRequest {
        HardwareRequest {
            codec: HardwareCodec::Av1,
            bit_depth: 8,
            quality: None,
            frames: 2,
            width,
            height,
            rate: [30, 1],
            bitrate_kbps: 1000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    fn encoder(width: u32, height: u32, change: impl FnOnce(&mut av1::EncoderConfig)) -> av1::Encoder {
        let mut cfg = av1::EncoderConfig::new(width, height, 30, 1);
        (cfg.color_primaries, cfg.transfer_characteristics, cfg.matrix_coefficients) = (1, 1, 1);
        change(&mut cfg);
        av1::Encoder::new(cfg).expect("encoder")
    }

    fn two_samples(enc: &mut av1::Encoder) -> [Vec<u8>; 2] {
        let (w, h) = (enc.config().width as usize, enc.config().height as usize);
        [40, 90].map(|v| {
            let (y, c) = (vec![v; w * h], vec![128; w.div_ceil(2) * h.div_ceil(2)]);
            enc.encode(&av1::Frame { y: &y, u: &c, v: &c, y_stride: w, uv_stride: w.div_ceil(2) }).expect("sample").data
        })
    }

    #[test]
    fn offline_shots_reject_cross_cut_repeats_clock_drift_and_short_ranges() {
        let [key, inter] = two_samples(&mut encoder(64, 64, |_| ()));
        let movie = HardwareRequest { frames: 33, quality: Some(70), ..request(64, 64) };
        let config = movie.av1_configuration(&key).unwrap();
        let mut packets = (0..33)
            .map(|i| super::super::HardwarePacket { pts: i, dts: i, key: i == 0, data: if i == 0 { key.clone() } else { inter.clone() } })
            .collect::<Vec<_>>();
        movie.offline_shot_entry(&config, &packets).unwrap();
        assert!(movie.closed_shot_entry(&config, &packets).is_err());
        assert!(movie.offline_shot_entry(&[], &packets).is_err());
        let short = HardwareRequest { rate: [60, 1], ..movie };
        assert!(short.offline_shot_entry(&config, &packets).is_err());
        packets[32].pts += 1;
        assert!(movie.offline_shot_entry(&config, &packets).is_err());
        packets[32].pts -= 1;
        packets[1].data = vec![0x1a, 1, 0x88];
        assert!(movie.offline_shot_entry(&config, &packets).is_err());
    }

    #[test]
    fn an_offline_trial_cannot_authorize_a_different_request_or_seed_movie_references() {
        let mut enc = encoder(64, 64, |_| ());
        let [key, inter] = two_samples(&mut enc);
        let movie = HardwareRequest { frames: 90, quality: Some(70), ..request(64, 64) };
        let plan = movie.reordered_av1_trial().unwrap();
        let crf = movie.offline_av1_crf().unwrap();
        let mut trial = ReorderedAv1::start(&plan, &key).unwrap();
        assert!(trial.trial_config().is_err());
        for i in 1..plan.frames {
            trial.push(if i == u64::from(plan.keyint) { &key } else { &inter }).unwrap();
        }
        let config = trial.trial_config().unwrap().to_vec();
        assert!(trial.admit(&movie, crf, &[]).is_err());
        assert!(trial.admit(&movie, crf + 1, &config).is_err());
        let different = HardwareRequest { rate: [25, 1], ..movie };
        assert!(trial.admit(&different, crf, &config).is_err());
        trial.admit(&movie, crf, &config).unwrap();
        assert!(trial.push(&inter).is_err());
        assert!(trial.push(&key).unwrap());
        assert!(trial.push(&[0x1a, 1, 0x88]).is_err());
        assert!(trial.finish().is_err());
    }

    #[test]
    fn static_card_checks_actual_sync_positions_inside_the_requested_maximum() {
        use super::super::{HardwarePacket, Samples};

        let mut encoder = encoder(64, 64, |_| ());
        let [key, inter] = two_samples(&mut encoder);
        let request = HardwareRequest { frames: 5, ..request(64, 64) };
        let check = |sync: &[i64]| {
            let mut samples = Samples::new(&request, 0);
            samples.card_period = Some(2);
            samples.submitted = request.frames;
            for n in 0..5 {
                let starts = sync.contains(&n);
                let data = if starts { key.clone() } else { inter.clone() };
                samples.one(HardwarePacket { data, key: starts, pts: n, dts: n })?;
            }
            samples.complete()
        };
        assert!(check(&[0, 2, 4]).is_ok());
        assert!(check(&[0, 2]).is_err());
        assert!(check(&[0, 1, 2, 4]).is_err());
    }

    #[test]
    fn a_real_stream_gives_the_encoders_own_configuration() {
        // The larger picture needs a level that has a tier bit.
        for (w, h) in [(64, 64), (127, 81), (1920, 1088)] {
            let mut enc = encoder(w, h, |_| ());
            let [key, inter] = two_samples(&mut enc);
            assert_eq!((picture(&key), picture(&inter)), (Ok(true), Ok(false)));
            let config = configuration(&key, &request(w, h), false).expect("configuration");
            assert_eq!(config.to_bytes(), enc.av1c(), "{w}x{h}");
            let geometry = geometry::Geometry::new(&config.config_obus, (w, h), 8).unwrap();
            geometry.sample(&key).unwrap();
            geometry.sample(&inter).unwrap();
            let trial = [key.as_slice(), inter.as_slice()];
            assert_eq!(request(w, h).av1_trial(trial.into_iter(), false, None).unwrap(), (config.to_bytes(), w));
            assert!(request(w, h).av1_trial(trial.into_iter(), false, Some(12)).is_err());
            // A shown inter prefix alone passes the picture-type check, but
            // lacks the references and render size needed for admission.
            let short = [key.as_slice(), &[0x32, 1, 0x30]];
            assert!(request(w, h).av1_trial(short.into_iter(), false, None).is_err());
            assert!(validate(&config.config_obus, &key).is_ok() && validate(&config.config_obus, &inter).is_ok());
        }
    }

    #[test]
    fn a_stream_that_is_not_what_was_asked_for_is_refused() {
        let [key, inter] = two_samples(&mut encoder(64, 64, |_| ()));
        assert!(configuration(&key, &request(64, 80), false).is_err());
        assert!(configuration(&inter, &request(64, 64), false).is_err());
        assert!(configuration(&key, &HardwareRequest { bit_depth: 10, ..request(64, 64) }, false).is_err());
        let [other, _] = two_samples(&mut encoder(64, 64, |cfg| cfg.matrix_coefficients = 9));
        assert!(configuration(&other, &request(64, 64), false).is_err());
        let sequence = configuration(&key, &request(64, 64), false).expect("configuration").config_obus;
        assert!(validate(&sequence, &other).is_err());
    }

    #[test]
    fn film_grain_must_match_the_recipe_at_trial_open_and_later_keys() {
        let r = request(64, 64);
        let [key, _] = two_samples(&mut encoder(64, 64, |_| ()));
        let plain = r.av1_configuration(&key).unwrap();
        assert!(r.av1_grain_configuration(&key).is_err());
        assert!(r.configuration(&plain, 0, true).is_err());

        // Only change the sequence header under test. The last syntax bit
        // immediately precedes the trailing one and byte alignment zeros.
        let mut unit = sequence_unit(&key).unwrap().unwrap().to_vec();
        let last = unit.len() - 1;
        let shift = unit[last].trailing_zeros() + 1;
        unit[last - (shift / 8) as usize] |= 1 << (shift % 8);
        assert!(r.av1_configuration(&unit).is_err());
        let grain = r.av1_grain_configuration(&unit).unwrap();
        assert!(r.validate_configuration(&grain, 0).is_err());
        assert!(r.configuration(&grain, 1, true).is_err());
        assert!(r.configuration(&grain, 0, true).is_ok());
        let second_model = [0x2a, 7, 4, 0xb5, 0x58, 0x90, 1, 0x80, 0x80];
        assert!(r.av1_grain_configuration(&[&unit[..], &second_model].concat()).unwrap_err().contains("AFGS1"));
        assert!(validate(&unit, &key).is_err());
        assert!(HardwareRequest { quality: Some(80), ..r }.av1_grain_configuration(&unit).is_err());
        for bitrate_kbps in [0, 49, 50, 100_000, 100_001] {
            let movie = HardwareRequest { bitrate_kbps, ..r };
            assert_eq!(movie.configuration(&grain, 0, true).is_ok(), (50..=100_000).contains(&bitrate_kbps));
        }
        for keyint in [0, 100_001] {
            assert!(HardwareRequest { keyint, ..r }.av1_grain_configuration(&unit).is_err());
        }
    }

    #[test]
    fn film_grain_rejects_an_independent_enabled_model_on_keys_and_inter_frames() {
        let r = request(64, 64);
        let [key, inter] = two_samples(&mut encoder(64, 64, |_| ()));
        let sequence = sequence_unit(&key).unwrap().unwrap();
        for kind in [&[4][..], &[0x84, 0], &[0x84, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0]] {
            let header = [0x2a, kind.len() as u8 + 6];
            let metadata = [&header[..], kind, &[0xb5, 0x58, 0x90, 1, 0x80, 0x80]].concat();
            let first = [&key[..], &metadata].concat();
            assert!(r.av1_trial(std::iter::once(first.as_slice()), false, None).unwrap_err().contains("AFGS1"));
            for picture in [&key, &inter] {
                assert!(validate(sequence, &[metadata.as_slice(), picture].concat()).is_err());
            }
        }
        // Disabled AFGS1, another oriented code and unrelated metadata.
        for (kind, code, flag) in [(4, 1, 0x40), (4, 2, 0x80), (1, 1, 0x80)] {
            let metadata = [0x2a, 7, kind, 0xb5, 0x58, 0x90, code, flag, 0x80];
            validate(sequence, &[&metadata[..], &inter].concat()).unwrap();
        }
    }

    #[test]
    fn a_sample_is_one_shown_picture() {
        let [key, inter] = two_samples(&mut encoder(64, 64, |_| ()));
        let sequence = configuration(&key, &request(64, 64), false).expect("configuration").config_obus;
        let bad: [Vec<u8>; 7] = [
            vec![],
            sequence.clone(),
            [&inter[..], &inter].concat(),
            [&[0x12, 0][..], &key].concat(),
            key[sequence.len()..].to_vec(),
            // show_existing_frame, then a hidden inter frame
            vec![0x32, 2, 0x80, 0],
            vec![0x32, 2, 0x20, 0],
        ];
        for sample in bad {
            assert!(picture(&sample).is_err(), "{:x?}", &sample[..sample.len().min(16)]);
        }
        for cut in 1..key.len().min(64) {
            assert!(picture(&key[..cut]).is_err(), "cut at {cut}");
        }
    }
}
