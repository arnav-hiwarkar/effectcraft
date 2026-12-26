//! Hand-written test protocol peer. The AVC prefixes come from this package's
//! avc.rs unit tests. Pass only the three colour codes through each fake slice.
use std::io::{self, Read, Write};

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let has = |option: &str, value: &str| args.windows(2).any(|pair| pair[0] == option && pair[1] == value);
    assert!(args.iter().any(|s| s == "-noauto_conversion_filters"));
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    if has("-hwaccel", "d3d11va") {
        assert!(has("-hwaccel_output_format", "d3d11") && has("-vf", "hwdownload,format=nv12"));
        let mut stream = Vec::new();
        input.read_to_end(&mut stream)?;
        for slice in stream.windows(8).filter(|n| n[..3] == [0, 0, 1] && matches!(n[3], 0x65 | 0x41)) {
            output.write_all(&[slice[5]; 128 * 128])?;
            output.write_all(&slice[6..8].repeat(64 * 64))?;
        }
        return Ok(());
    }
    assert!(has("-vf", "hwupload,format=d3d11") && has("-hw_encoding", "1") && has("-c:v", "h264_mf"));
    let corrupt = has("-rate_control", "cbr");
    assert!(corrupt || has("-rate_control", "pc_vbr"));
    eprintln!("#tb 0: 1/30\n#codec_id 0: h264\n#dimensions 0: 128x128");
    let mut frame = [0; 24576];
    let mut index = 0;
    while input.read_exact(&mut frame).is_ok() {
        let mut packet = if matches!(index, 0 | 2 | 11) {
            vec![0, 0, 1, 0x67, 100, 0, 30, 0xac, 0xb4, 0x10, 0x23, 0x20, 0, 0, 1, 0x68, 0xe0, 0, 0, 1, 0x65, 0xb8]
        } else {
            vec![0, 0, 1, 0x41, 0xe0]
        };
        // Deliberately swap U and V on the negative arm. Keep the checksum
        // and encoded timing consistent so only the decoder can detect it.
        let mut codes = [frame[0], frame[16384], frame[16385]];
        if corrupt {
            codes.swap(1, 2);
        }
        if index >= 11 {
            codes = [16, 128, 128];
        }
        packet.extend_from_slice(&codes);
        let (mut a, mut b) = (0u32, 0u32);
        for &byte in &packet {
            a += u32::from(byte);
            b += a;
        }
        eprintln!("0,{index},{index},1,{},0x{:08x}", packet.len(), (b << 16) | a);
        output.write_all(&packet)?;
        output.flush()?;
        index += 1;
    }
    Ok(())
}
