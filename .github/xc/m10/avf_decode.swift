// Fork-only cell M10, macOS side: decode an MP4's first audio track with AVFoundation to
// interleaved stereo float32 at 48 kHz, the way an AVFoundation player reads the movie.
//
// Usage: avf_decode <in.mp4> <out-prefix>
// Writes <out-prefix>.avf-track.f32 (AVAssetReaderTrackOutput) and <out-prefix>.avf-mix.f32
// (AVAssetReaderAudioMixOutput) on the movie timeline: each buffer's samples are placed at its
// output presentation time (frame index = time x 48 000), so a delayed buffer shows as an offset,
// not a shifted array; a buffer's start/end trim is cut first. Prints one JSON line per output: first time, buffers, gaps and overlaps
// between consecutive buffers (in frames), and frames dropped before time 0.
import AVFoundation
import Foundation

let rate = 48_000.0
let args = CommandLine.arguments
guard args.count == 3 else {
    FileHandle.standardError.write("usage: avf_decode <in.mp4> <out-prefix>\n".data(using: .utf8)!)
    exit(2)
}
let asset = AVURLAsset(url: URL(fileURLWithPath: args[1]))
let settings: [String: Any] = [
    AVFormatIDKey: kAudioFormatLinearPCM,
    AVLinearPCMBitDepthKey: 32,
    AVLinearPCMIsFloatKey: true,
    AVLinearPCMIsBigEndianKey: false,
    AVLinearPCMIsNonInterleaved: false,
    AVSampleRateKey: rate,
    AVNumberOfChannelsKey: 2,
]

struct Stats: Encodable {
    var first_time: Double? = nil
    var buffers = 0
    var gaps = 0
    var overlaps = 0
    var dropped_before_zero = 0
    var trimmed_buffers = 0
}

func drain(_ output: AVAssetReaderOutput, into path: String) throws -> Stats {
    let reader = try AVAssetReader(asset: asset)
    reader.add(output)
    guard reader.startReading() else { throw reader.error ?? NSError(domain: "avf", code: 1) }
    var timeline = [Float]()
    var stats = Stats()
    var expected: Int? = nil
    while let buffer = output.copyNextSampleBuffer() {
        guard let block = CMSampleBufferGetDataBuffer(buffer) else { continue }
        let time = CMSampleBufferGetOutputPresentationTimeStamp(buffer).seconds
        if stats.first_time == nil { stats.first_time = time }
        stats.buffers += 1
        let start = Int((time * rate).rounded())
        let length = CMBlockBufferGetDataLength(block)
        guard length > 0 else { continue }
        var chunk = [Float](repeating: 0, count: length / 4)
        let status = chunk.withUnsafeMutableBytes { CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: $0.baseAddress!) }
        guard status == kCMBlockBufferNoErr else { throw NSError(domain: "avf", code: Int(status)) }
        // Output PTS already counts a start trim: drop the trimmed frames before placing the rest.
        let trimmed = { (key: CFString) -> Int in
            guard let t = CMGetAttachment(buffer, key: key, attachmentModeOut: nil) as? NSDictionary else { return 0 }
            return Int((CMTimeMakeFromDictionary(t as CFDictionary).seconds * rate).rounded())
        }
        let (trimStart, trimEnd) = (trimmed(kCMSampleBufferAttachmentKey_TrimDurationAtStart), trimmed(kCMSampleBufferAttachmentKey_TrimDurationAtEnd))
        if trimStart + trimEnd > 0 { stats.trimmed_buffers += 1 }
        let kept = max(0, chunk.count / 2 - trimStart - trimEnd)
        chunk = Array(chunk[min(chunk.count, trimStart * 2)..<min(chunk.count, (trimStart + kept) * 2)])
        let frames = chunk.count / 2
        if let e = expected {
            if start > e { stats.gaps += start - e } else if start < e { stats.overlaps += e - start }
        }
        expected = start + frames
        for f in 0..<frames {
            let at = start + f
            if at < 0 { stats.dropped_before_zero += 1; continue }
            if timeline.count < (at + 1) * 2 { timeline += [Float](repeating: 0, count: (at + 1) * 2 - timeline.count) }
            timeline[at * 2] = chunk[f * 2]
            timeline[at * 2 + 1] = chunk[f * 2 + 1]
        }
    }
    guard reader.status == .completed else { throw reader.error ?? NSError(domain: "avf", code: 2) }
    try timeline.withUnsafeBytes { try Data($0).write(to: URL(fileURLWithPath: path)) }
    return stats
}

let tracks = try await asset.loadTracks(withMediaType: .audio)
guard let track = tracks.first else {
    FileHandle.standardError.write("no audio track\n".data(using: .utf8)!)
    exit(1)
}
let trackStats = try drain(AVAssetReaderTrackOutput(track: track, outputSettings: settings), into: args[2] + ".avf-track.f32")
let mixStats = try drain(AVAssetReaderAudioMixOutput(audioTracks: [track], audioSettings: settings), into: args[2] + ".avf-mix.f32")
let json = try JSONEncoder().encode(["avf-track": trackStats, "avf-mix": mixStats])
print(String(data: json, encoding: .utf8)!)
