// Fork CI only. A deterministic pipe peer for the real hwencode-provider.
// HEVC syntax prefixes derived from this repository's hevc::tests::probe(1, 8).
// These are parser inputs, not decodable video or evidence of hardware use.
use std::io::{Read, Write};

fn main() {
    let args: Vec<_> = std::env::args().collect();
    let arg = |name: &str| args.windows(2).find(|a| a[0] == name).unwrap()[1].as_str();
    let spatial = arg("-spatial-aq") == "1";
    let temporal = arg("-temporal-aq") == "1";
    let ahead = arg("-rc-lookahead") != "0";
    assert!(u8::from(spatial) + u8::from(temporal) + u8::from(ahead) <= 1);
    let ignore = arg("-b:v") == "2000k";
    let force = arg("-force_key_frames");
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let mut frame = [0; 128 * 128 * 3 / 2];
    let mut sent = 0;
    let mut received = 0;
    let mut alternate = false;
    eprintln!("#tb 0: 1/30\n#codec_id 0: hevc\n#dimensions 0: 128x128");
    loop {
        let eof = input.read_exact(&mut frame).is_err();
        if !eof {
            if received == 3 {
                alternate = frame[0] == 96;
            }
            received += 1;
            // Exercise the full declared delay and output the tail only at EOF.
            if received <= 8 {
                continue;
            }
        }
        if sent == received {
            break;
        }
        let reset = matches!((arg("-b:v"), sent), ("3000k", 2) | ("4000k", 9) | ("5000k", 16));
        let mut packet = if sent == 0 || sent == 6 || sent == 15 || reset {
            assert!(force.contains("eq(n,6)") && force.contains("gte(n,15)"));
            vec![
                0, 0, 1, 0x40, 1, 0x0c, 1, 0xff, 0xff, 0, 0, 1, 0x42, 1, 1, 1, 0x20, 0, 0, 3, 0, 0x90, 0, 0, 3, 0, 0, 3, 0, 120, 160, 16, 32, 32, 94, 176, 0,
                0, 1, 0x44, 1, 0xc1, 0, 0, 1, 0x26, 1, 0xae,
            ]
        } else {
            vec![0, 0, 1, 2, 1, 0xd4]
        };
        if spatial || temporal || ahead {
            if ignore {
                packet.extend([0, 0, 1, 80, 1, 0x80]); // metadata-only change
            } else {
                packet.push(0x80);
                if ahead && alternate && sent == 1 {
                    packet.push(0x40);
                }
            }
        }
        let (mut a, mut b) = (0u32, 0u32);
        for byte in &packet {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        eprintln!("0,{sent},{sent},1,{},0x{:08x}", packet.len(), (b << 16) | a);
        out.write_all(&packet).unwrap();
        out.flush().unwrap();
        sent += 1;
    }
}
