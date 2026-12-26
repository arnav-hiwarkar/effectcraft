//! Binary framing for one AV1 stream per connection. Separate from the hardware helper's JSON lines.

use std::io::{self, Read, Write};

use super::{Av1Config, RateControl, invalid};

pub const PROTOCOL: u16 = 2;
pub const MAX_PACKET_BYTES: usize = 64 * 1024 * 1024;
const MAX_BACKENDS: usize = 16;
const MAX_NAME: usize = 128;
const MAX_ERROR: usize = 4096;
pub(super) const MAX_SLOTS: u8 = 8;
const HEADER: usize = 3; // protocol and tag
const PACKET_HEADER: usize = HEADER + 8 + 8 + 1;
const MAX_BODY: usize = PACKET_HEADER + MAX_PACKET_BYTES;

const HELLO: u8 = 1;
const OPEN: u8 = 2;
const FRAME: u8 = 3;
const PACKET: u8 = 4;
const FLUSH: u8 = 5;
const CLOSE: u8 = 6;
const ERROR: u8 = 7;
const OPENED: u8 = 8;

/// Backend declaration only. A transport still needs independent bitstream validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenReceipt {
    pub backend: String,
    pub backend_version: String,
    pub config: Av1Config,
    /// Maximum number of later inputs required to emit a packet.
    pub delay: u8,
    /// Fixed av1C header only. This subset requires in-band sequence headers.
    pub av1c: [u8; 4],
}

impl OpenReceipt {
    pub(super) fn validate(&self) -> io::Result<()> {
        self.config.validate()?;
        check((1..=MAX_NAME).contains(&self.backend_version.len()) && !self.backend_version.trim().is_empty(), "invalid backend version")?;
        check(self.delay < MAX_SLOTS, "unsupported encoder delay")?;
        let level = self.config.level_idx.ok_or_else(|| invalid("backend must resolve AV1 level"))?;
        // Marker/version 1, Main profile and tier, 8-bit 4:2:0, unknown chroma
        // position, no initial presentation delay or optional config OBUs.
        check(matches!(level, 0 | 1 | 4 | 5 | 8 | 9 | 12..=19) && self.config.bit_depth == 8 && self.av1c == [0x81, level, 0x0c, 0], "unsupported av1C")
    }
}

/// One length-prefixed message. All integers are little endian. The u32 length excludes
/// itself and includes a u16 protocol version and u8 tag. Text is nonempty UTF-8 with a
/// u16 byte count. Version and backend strings are at most 128 bytes each.
///
/// One session starts with the helper's Hello. The host opens one advertised backend,
/// waits for Opened, submits frames, sends Flush and waits for the helper to echo Flush after all packets,
/// then sends Close. Error ends the session. This codec checks individual messages only.
/// The caller manages order, slot ownership and the transport of the input planes.
///
/// 1. Hello carries the version in the common header, then helper version, u8 backend
///    count (at most 16) and backend names.
/// 2. Open carries the backend name, u8 slot count (4–8) and [`Av1Config`] in field order. Level 255 means
///    auto. Rate control is u8 tag 0 + u8 CRF or tag 1 + u32 kbps.
/// 3. Frame names a host slot (0–7) of tightly packed Y, U, V planes, chroma dimensions
///    rounded up, 10-bit samples in little-endian u16 words. The helper echoes Frame
///    when the slot can be reused, independently of packet delay.
/// 4. Packet carries signed timestamps, a 0/1 keyframe flag and one AV1 temporal unit
///    filling the rest of the message (1 byte to 64 MiB). The first unit must include
///    a sequence header consistent with Opened. No reordering or hidden outputs.
///    All timestamps are in 1/fps_num seconds, one frame spans fps_den units.
/// 5. Flush has no payload.
/// 6. Close has no payload.
/// 7. Error carries a diagnostic of at most 4096 bytes.
/// 8. Opened carries backend name, backend version, accepted config with explicit
///    level, u8 delay and exactly four av1C bytes. Unsupported requests use Error.
#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Hello { protocol: u16, helper_version: String, backends: Vec<String> },
    Open { backend: String, config: Av1Config, slots: u8 },
    Opened(OpenReceipt),
    Frame { pts: i64, slot: u8 },
    Packet { pts: i64, dts: i64, keyframe: bool, bytes: Vec<u8> },
    Flush,
    Close,
    Error { message: String },
}

fn check(condition: bool, reason: &'static str) -> io::Result<()> {
    if condition { Ok(()) } else { Err(invalid(reason)) }
}

fn put_text(out: &mut Vec<u8>, text: &str, max: usize) -> io::Result<()> {
    check((1..=max).contains(&text.len()), "invalid text length")?;
    out.extend_from_slice(&(text.len() as u16).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

fn put_config(out: &mut Vec<u8>, config: &Av1Config) -> io::Result<()> {
    config.validate()?;
    out.extend_from_slice(&config.width.to_le_bytes());
    out.extend_from_slice(&config.height.to_le_bytes());
    out.extend_from_slice(&config.fps_num.to_le_bytes());
    out.extend_from_slice(&config.fps_den.to_le_bytes());
    out.extend_from_slice(&[config.bit_depth, config.level_idx.unwrap_or(u8::MAX)]);
    out.extend_from_slice(&config.color);
    out.push(config.preset);
    match config.rate_control {
        RateControl::Crf(crf) => out.extend_from_slice(&[0, crf]),
        RateControl::BitrateKbps(kbps) => {
            out.push(1);
            out.extend_from_slice(&kbps.to_le_bytes());
        }
    }
    out.extend_from_slice(&config.keyframe_interval.to_le_bytes());
    Ok(())
}

impl Message {
    /// Validate before writing even the prefix. Packet bytes go directly to the writer.
    pub fn write_to(&self, mut out: impl Write) -> io::Result<()> {
        let mut header = PROTOCOL.to_le_bytes().to_vec();
        let mut payload: &[u8] = &[];
        match self {
            Self::Hello { protocol, helper_version, backends } => {
                check(*protocol == PROTOCOL, "unknown encoder protocol")?;
                check(backends.len() <= MAX_BACKENDS, "too many backends")?;
                header.push(HELLO);
                put_text(&mut header, helper_version, MAX_NAME)?;
                header.push(backends.len() as u8);
                for backend in backends {
                    put_text(&mut header, backend, MAX_NAME)?;
                }
            }
            Self::Open { backend, config, slots } => {
                check((4..=MAX_SLOTS).contains(slots), "invalid slot count")?;
                header.push(OPEN);
                put_text(&mut header, backend, MAX_NAME)?;
                header.push(*slots);
                put_config(&mut header, config)?;
            }
            Self::Opened(receipt) => {
                receipt.validate()?;
                header.push(OPENED);
                put_text(&mut header, &receipt.backend, MAX_NAME)?;
                put_text(&mut header, &receipt.backend_version, MAX_NAME)?;
                put_config(&mut header, &receipt.config)?;
                header.push(receipt.delay);
                header.extend_from_slice(&receipt.av1c);
            }
            Self::Frame { pts, slot } => {
                check(*slot < MAX_SLOTS, "invalid frame slot")?;
                header.push(FRAME);
                header.extend_from_slice(&pts.to_le_bytes());
                header.push(*slot);
            }
            Self::Packet { pts, dts, keyframe, bytes } => {
                check((1..=MAX_PACKET_BYTES).contains(&bytes.len()), "invalid packet length")?;
                header.push(PACKET);
                header.extend_from_slice(&pts.to_le_bytes());
                header.extend_from_slice(&dts.to_le_bytes());
                header.push(u8::from(*keyframe));
                payload = bytes;
            }
            Self::Flush => header.push(FLUSH),
            Self::Close => header.push(CLOSE),
            Self::Error { message } => {
                header.push(ERROR);
                put_text(&mut header, message, MAX_ERROR)?;
            }
        }
        let len = (header.len() + payload.len()) as u32;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(&header)?;
        out.write_all(payload)
    }

    /// Read exactly one message. Discard the connection after any error. A short length
    /// cannot borrow bytes from the next message, even inside a length-prefixed string.
    pub fn read_from(mut input: impl Read) -> io::Result<Self> {
        let len = u32::from_le_bytes(read_array(&mut input)?) as usize;
        check((HEADER..=MAX_BODY).contains(&len), "invalid encoder message length")?;
        let mut body = input.take(len as u64);
        let protocol = u16::from_le_bytes(read_array(&mut body)?);
        check(protocol == PROTOCOL, "unknown encoder protocol")?;
        let [tag] = read_array::<1>(&mut body)?;
        // Error is the largest control message. Only a packet can use the bulk data budget.
        check(tag == PACKET || len <= HEADER + 2 + MAX_ERROR, "oversized encoder control message")?;
        let message = match tag {
            HELLO => {
                let helper_version = read_text(&mut body, MAX_NAME)?;
                let [count] = read_array::<1>(&mut body)?;
                check(usize::from(count) <= MAX_BACKENDS, "too many backends")?;
                let backends = (0..count).map(|_| read_text(&mut body, MAX_NAME)).collect::<io::Result<_>>()?;
                Self::Hello { protocol, helper_version, backends }
            }
            OPEN => {
                let backend = read_text(&mut body, MAX_NAME)?;
                let [slots] = read_array::<1>(&mut body)?;
                check((4..=MAX_SLOTS).contains(&slots), "invalid slot count")?;
                Self::Open { backend, slots, config: read_config(&mut body)? }
            }
            OPENED => {
                let receipt = OpenReceipt {
                    backend: read_text(&mut body, MAX_NAME)?,
                    backend_version: read_text(&mut body, MAX_NAME)?,
                    config: read_config(&mut body)?,
                    delay: u8::from_le_bytes(read_array(&mut body)?),
                    av1c: read_array(&mut body)?,
                };
                receipt.validate()?;
                Self::Opened(receipt)
            }
            FRAME => {
                let pts = i64::from_le_bytes(read_array(&mut body)?);
                let [slot] = read_array::<1>(&mut body)?;
                check(slot < MAX_SLOTS, "invalid frame slot")?;
                Self::Frame { pts, slot }
            }
            PACKET => {
                let pts = i64::from_le_bytes(read_array(&mut body)?);
                let dts = i64::from_le_bytes(read_array(&mut body)?);
                let [flag] = read_array::<1>(&mut body)?;
                check(flag <= 1, "invalid keyframe flag")?;
                check((1..=MAX_PACKET_BYTES as u64).contains(&body.limit()), "invalid packet length")?;
                let mut bytes = Vec::new();
                // A growth read can double capacity while probing EOF at the packet limit.
                let size = body.limit() as usize;
                bytes.try_reserve_exact(size).map_err(io::Error::other)?;
                bytes.resize(size, 0);
                body.read_exact(&mut bytes)?;
                Self::Packet { pts, dts, keyframe: flag == 1, bytes }
            }
            FLUSH => Self::Flush,
            CLOSE => Self::Close,
            ERROR => Self::Error { message: read_text(&mut body, MAX_ERROR)? },
            _ => return Err(invalid("unknown encoder message")),
        };
        check(body.limit() == 0, "truncated packet or trailing message data")?;
        Ok(message)
    }
}

fn read_array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_text(input: &mut impl Read, max: usize) -> io::Result<String> {
    let len = usize::from(u16::from_le_bytes(read_array(input)?));
    check((1..=max).contains(&len), "invalid text length")?;
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| invalid("invalid UTF-8"))
}

fn read_config(input: &mut impl Read) -> io::Result<Av1Config> {
    let width = u16::from_le_bytes(read_array(input)?);
    let height = u16::from_le_bytes(read_array(input)?);
    let fps_num = u32::from_le_bytes(read_array(input)?);
    let fps_den = u32::from_le_bytes(read_array(input)?);
    let [bit_depth, level] = read_array::<2>(input)?;
    let color = read_array(input)?;
    let [preset, mode] = read_array::<2>(input)?;
    let rate_control = match mode {
        0 => RateControl::Crf(u8::from_le_bytes(read_array(input)?)),
        1 => RateControl::BitrateKbps(u32::from_le_bytes(read_array(input)?)),
        _ => return Err(invalid("invalid rate control mode")),
    };
    let keyframe_interval = u32::from_le_bytes(read_array(input)?);
    let level_idx = (level != u8::MAX).then_some(level);
    let config = Av1Config { width, height, fps_num, fps_den, bit_depth, level_idx, color, preset, rate_control, keyframe_interval };
    config.validate()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(message: &Message) -> Vec<u8> {
        let mut bytes = Vec::new();
        message.write_to(&mut bytes).unwrap();
        bytes
    }

    fn messages() -> Vec<Message> {
        let config = Av1Config {
            width: 1920,
            height: 1080,
            fps_num: 24_000,
            fps_den: 1001,
            bit_depth: 10,
            level_idx: Some(9),
            color: [9, 16, 1],
            preset: 7,
            rate_control: RateControl::Crf(34),
            keyframe_interval: 48,
        };
        let other = Av1Config { level_idx: None, rate_control: RateControl::BitrateKbps(120_000), ..config };
        vec![
            Message::Hello { protocol: PROTOCOL, helper_version: "1.2".into(), backends: vec!["a".into(), "b".into()] },
            Message::Open { backend: "a".into(), config, slots: 8 },
            Message::Open { backend: "b".into(), config: other, slots: 4 },
            Message::Opened(OpenReceipt {
                backend: "libaom".into(),
                backend_version: "test".into(),
                config: Av1Config { bit_depth: 8, color: [1, 1, 1], level_idx: Some(9), ..other },
                delay: 3,
                av1c: [0x81, 9, 0x0c, 0],
            }),
            Message::Frame { pts: 1001, slot: 3 },
            Message::Packet { pts: 0, dts: -1001, keyframe: true, bytes: vec![0, 255, 10, 0] },
            Message::Packet { pts: 1001, dts: 0, keyframe: false, bytes: vec![17] },
            Message::Flush,
            Message::Close,
            Message::Error { message: "can't encode 33×17".into() },
        ]
    }

    #[test]
    fn reads_one_message_at_a_time_and_rejects_every_truncation() {
        let mut stream = Vec::new();
        for message in messages() {
            let bytes = encoded(&message);
            for cut in 0..bytes.len() {
                assert!(Message::read_from(&bytes[..cut]).is_err(), "{message:?} cut at {cut}");
            }
            stream.extend(bytes);
        }
        let mut input = stream.as_slice();
        for message in messages() {
            assert_eq!(Message::read_from(&mut input).unwrap(), message);
        }
        assert!(input.is_empty());
    }

    #[test]
    fn v2_frame_layout_is_stable_across_implementations() {
        let frame = Message::Frame { pts: 1001, slot: 2 };
        let bytes = [12, 0, 0, 0, 2, 0, 3, 0xe9, 3, 0, 0, 0, 0, 0, 0, 2];
        assert_eq!(encoded(&frame), bytes);
        assert_eq!(Message::read_from(bytes.as_slice()).unwrap(), frame);
    }

    #[test]
    fn short_envelope_cannot_consume_the_next_message() {
        // Error declares two bytes of text but only one fits inside its envelope.
        let mut bytes = vec![6, 0, 0, 0, 2, 0, ERROR, 2, 0, b'x'];
        let next = encoded(&Message::Close);
        bytes.extend_from_slice(&next);
        let mut input = bytes.as_slice();
        assert!(Message::read_from(&mut input).is_err());
        assert!(input.ends_with(&next));
    }

    #[test]
    fn open_rejects_out_of_range_controls_instead_of_clamping_wire_data() {
        for message in messages() {
            if let Message::Open { backend, mut config, slots } = message {
                let mut bytes = encoded(&Message::Open { backend: backend.clone(), config, slots });
                // The final field is the keyframe distance. Auto must be resolved by the host.
                let end = bytes.len();
                bytes[end - 4..].fill(0);
                assert!(Message::read_from(bytes.as_slice()).is_err());
                config.keyframe_interval = 0;
                let mut out = Vec::new();
                assert!(Message::Open { backend, config, slots }.write_to(&mut out).is_err());
                assert!(out.is_empty());
            }
        }
    }

    #[test]
    fn rejects_invalid_envelopes_before_reading_payloads() {
        for len in [0, (MAX_BODY + 1) as u32, u32::MAX] {
            assert_eq!(Message::read_from(len.to_le_bytes().as_slice()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        for bytes in [
            &[7, 0, 0, 0, 1, 0, HELLO, 1, 0, b'x', 0][..],
            &[0, 0, 1, 0, 2, 0, OPEN],
            &[3, 0, 0, 0, 2, 0, 255],
            &[4, 0, 0, 0, 2, 0, FLUSH, 0],
            &[6, 0, 0, 0, 2, 0, ERROR, 1, 0, 255],
            &[5, 0, 0, 0, 2, 0, ERROR, 255, 255],
            &[7, 0, 0, 0, 2, 0, HELLO, 1, 0, b'x', 255],
        ] {
            assert_eq!(Message::read_from(bytes).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn invalid_messages_leave_the_writer_untouched() {
        for message in [
            Message::Hello { protocol: PROTOCOL + 1, helper_version: "1".into(), backends: vec![] },
            Message::Hello { protocol: PROTOCOL, helper_version: "1".into(), backends: vec!["a".into(); MAX_BACKENDS + 1] },
            Message::Hello { protocol: PROTOCOL, helper_version: "1".into(), backends: vec!["x".repeat(MAX_NAME + 1)] },
            Message::Error { message: "x".repeat(MAX_ERROR + 1) },
            Message::Packet { pts: 0, dts: 0, keyframe: false, bytes: vec![] },
            Message::Frame { pts: 0, slot: 8 },
        ] {
            let mut bytes = Vec::new();
            assert!(message.write_to(&mut bytes).is_err());
            assert!(bytes.is_empty());
        }
    }
}
