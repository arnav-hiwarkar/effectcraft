//! Bounds shared by capture and replay of one complete, rate-controlled MP4 history.
//! The disk representation is the ordinary sealed encoded entry.

/// The entire sealed file, including source records, packet headers and checksum.
pub const MAX_FILE: u64 = 1 << 30;
/// Serialized dependency list including its count.
pub const MAX_LIST: usize = 1 << 20;
/// Payload of one video sample.
pub const MAX_PACKET: usize = 64 << 20;
/// A single stream with one video sample per frame.
pub const MAX_PACKETS: usize = 1 << 16;
