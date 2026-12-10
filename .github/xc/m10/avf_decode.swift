// Fork-only cell M10, macOS side: decode an MP4's first audio track with AVFoundation to
// interleaved stereo float32 at 48 kHz, the way an AVFoundation player reads the movie.
//
// Usage: avf_decode <in.mp4> <out-prefix>
// Writes <out-prefix>.avf-track.f32 (AVAssetReaderTrackOutput) and <out-prefix>.avf-mix.f32
// (AVAssetReaderAudioMixOutput), and prints one JSON line with each first buffer's time.
import AVFoundation
import Foundation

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
    AVSampleRateKey: 48_000,
    AVNumberOfChannelsKey: 2,
]

func drain(_ output: AVAssetReaderOutput, into path: String) throws -> Double {
    let reader = try AVAssetReader(asset: asset)
    reader.add(output)
    guard reader.startReading() else { throw reader.error ?? NSError(domain: "avf", code: 1) }
    var data = Data()
    var first = Double.nan
    while let buffer = output.copyNextSampleBuffer() {
        if first.isNaN { first = CMSampleBufferGetPresentationTimeStamp(buffer).seconds }
        guard let block = CMSampleBufferGetDataBuffer(buffer) else { continue }
        let length = CMBlockBufferGetDataLength(block)
        var chunk = Data(count: length)
        let status = chunk.withUnsafeMutableBytes { CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: $0.baseAddress!) }
        guard status == kCMBlockBufferNoErr else { throw NSError(domain: "avf", code: Int(status)) }
        data.append(chunk)
    }
    guard reader.status == .completed else { throw reader.error ?? NSError(domain: "avf", code: 2) }
    try data.write(to: URL(fileURLWithPath: path))
    return first
}

let tracks = try await asset.loadTracks(withMediaType: .audio)
guard let track = tracks.first else {
    FileHandle.standardError.write("no audio track\n".data(using: .utf8)!)
    exit(1)
}
let trackFirst = try drain(AVAssetReaderTrackOutput(track: track, outputSettings: settings), into: args[2] + ".avf-track.f32")
let mixFirst = try drain(AVAssetReaderAudioMixOutput(audioTracks: [track], audioSettings: settings), into: args[2] + ".avf-mix.f32")
print("{\"track_first_pts\":\(trackFirst),\"mix_first_pts\":\(mixFirst)}")
