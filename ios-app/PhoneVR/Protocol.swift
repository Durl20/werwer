import Foundation

enum PhoneVRProtocol {
    static let magic: [UInt8] = [0x50, 0x56, 0x52, 0x31] // "PVR1"
    static let defaultVideoPort: UInt16 = 9943
    static let defaultControlPort: UInt16 = 9944
    static let defaultUsbPort: UInt16 = 9945

    static let pktImuPose: UInt8 = 0x01
    static let pktClientConfig: UInt8 = 0x02
    static let pktPose6Dof: UInt8 = 0x05
    static let pktVideoChunk: UInt8 = 0x10

    static let flagIdr: UInt8 = 0x01
    static let flagHevc: UInt8 = 0x02
    static let videoChunkHeaderSize = 29

    struct VideoChunk {
        let frameId: UInt32
        let chunkIdx: UInt16
        let totalChunks: UInt16
        let flags: UInt8
        let poseSeq: UInt32
        let timestampNs: UInt64
        let payloadLen: UInt16
    }

    static func encodeImuPose(
        seq: UInt32,
        timestampNs: UInt64,
        quat: SIMD4<Float>,
        angVel: SIMD3<Float>,
        accel: SIMD3<Float>,
        is6Dof: Bool = false
    ) -> Data {
        var data = Data(capacity: 57)
        data.append(contentsOf: magic)
        data.append(is6Dof ? pktPose6Dof : pktImuPose)
        appendLE(&data, seq)
        appendLE(&data, timestampNs)
        appendLE(&data, quat.x.bitPattern)
        appendLE(&data, quat.y.bitPattern)
        appendLE(&data, quat.z.bitPattern)
        appendLE(&data, quat.w.bitPattern)
        appendLE(&data, angVel.x.bitPattern)
        appendLE(&data, angVel.y.bitPattern)
        appendLE(&data, angVel.z.bitPattern)
        appendLE(&data, accel.x.bitPattern)
        appendLE(&data, accel.y.bitPattern)
        appendLE(&data, accel.z.bitPattern)
        return data
    }

    static func encodeClientConfig(
        width: UInt16,
        height: UInt16,
        refreshHz: UInt16,
        ipdMm: Float,
        hevc: Bool,
        bitrateKbps: UInt32,
        videoPort: UInt16
    ) -> Data {
        var data = Data(capacity: 22)
        data.append(contentsOf: magic)
        data.append(pktClientConfig)
        appendLE(&data, width)
        appendLE(&data, height)
        appendLE(&data, refreshHz)
        appendLE(&data, ipdMm.bitPattern)
        data.append(hevc ? 1 : 0)
        appendLE(&data, bitrateKbps)
        appendLE(&data, videoPort)
        return data
    }

    static func decodeVideoChunkHeader(_ data: Data) -> VideoChunk? {
        guard data.count >= videoChunkHeaderSize else { return nil }
        return data.withUnsafeBytes { raw -> VideoChunk? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            guard base[0] == magic[0], base[1] == magic[1], base[2] == magic[2], base[3] == magic[3] else {
                return nil
            }
            guard base[4] == pktVideoChunk else { return nil }

            let frameId = readU32LE(base, 5)
            let chunkIdx = readU16LE(base, 9)
            let totalChunks = readU16LE(base, 11)
            let flags = base[13]
            let poseSeq = readU32LE(base, 14)
            let timestampNs = readU64LE(base, 18)
            let payloadLen = readU16LE(base, 26)

            guard totalChunks > 0, totalChunks <= 4096,
                  chunkIdx < totalChunks,
                  videoChunkHeaderSize + Int(payloadLen) <= data.count else {
                return nil
            }
            return VideoChunk(
                frameId: frameId,
                chunkIdx: chunkIdx,
                totalChunks: totalChunks,
                flags: flags,
                poseSeq: poseSeq,
                timestampNs: timestampNs,
                payloadLen: payloadLen
            )
        }
    }

    static func decodeU32LE(_ data: Data, offset: Int = 0) -> UInt32? {
        guard data.count >= offset + 4 else { return nil }
        return data.withUnsafeBytes { raw -> UInt32 in
            let p = raw.baseAddress!.assumingMemoryBound(to: UInt8.self)
            return readU32LE(p, offset)
        }
    }

    private static func appendLE<T: FixedWidthInteger>(_ data: inout Data, _ value: T) {
        var le = value.littleEndian
        withUnsafeBytes(of: &le) { data.append(contentsOf: $0) }
    }

    private static func readU16LE(_ p: UnsafePointer<UInt8>, _ off: Int) -> UInt16 {
        UInt16(p[off]) | (UInt16(p[off + 1]) << 8)
    }

    private static func readU32LE(_ p: UnsafePointer<UInt8>, _ off: Int) -> UInt32 {
        UInt32(p[off])
            | (UInt32(p[off + 1]) << 8)
            | (UInt32(p[off + 2]) << 16)
            | (UInt32(p[off + 3]) << 24)
    }

    private static func readU64LE(_ p: UnsafePointer<UInt8>, _ off: Int) -> UInt64 {
        var v: UInt64 = 0
        for i in 0..<8 {
            v |= UInt64(p[off + i]) << (i * 8)
        }
        return v
    }
}

final class FrameReassembler {
    struct AssembledFrame {
        let frameId: UInt32
        let flags: UInt8
        let poseSeq: UInt32
        let timestampNs: UInt64
        let data: Data
    }

    private var currentFrameId: UInt32 = 0
    private var lastCompletedFrameId: UInt32 = 0
    private var hasCompleted = false
    private var hasActive = false
    private var totalChunks = 0
    private var receivedCount = 0
    private var chunks: [Data?] = []
    private var currentFlags: UInt8 = 0
    private var currentPoseSeq: UInt32 = 0
    private var currentTimestampNs: UInt64 = 0

    func pushChunk(_ hdr: PhoneVRProtocol.VideoChunk, packet: Data) -> AssembledFrame? {
        let start = packet.startIndex + PhoneVRProtocol.videoChunkHeaderSize
        let end = start + Int(hdr.payloadLen)
        guard hdr.totalChunks > 0, hdr.totalChunks <= 4096,
              Int(hdr.chunkIdx) < Int(hdr.totalChunks),
              end <= packet.endIndex else {
            return nil
        }

        // Detect server restart (frameId reset to 1..5) and ignore late chunks from completed frames
        if hasCompleted {
            if hdr.frameId <= 5 && lastCompletedFrameId > 10 {
                hasCompleted = false
                hasActive = false
            } else {
                let delta = Int32(bitPattern: hdr.frameId &- lastCompletedFrameId)
                if delta <= 0 && delta > -1000 {
                    return nil
                }
            }
        }

        // Ignore stale older frames if a newer multi-chunk frame is currently assembling
        if hasActive && hdr.frameId != currentFrameId {
            let delta = Int32(bitPattern: hdr.frameId &- currentFrameId)
            if delta < 0 && delta > -1000 {
                return nil
            }
        }

        // Fast path for single-chunk frames
        if hdr.totalChunks == 1 {
            hasActive = false
            chunks.removeAll(keepingCapacity: true)
            lastCompletedFrameId = hdr.frameId
            hasCompleted = true
            return AssembledFrame(
                frameId: hdr.frameId,
                flags: hdr.flags,
                poseSeq: hdr.poseSeq,
                timestampNs: hdr.timestampNs,
                data: Data(packet[start..<end])
            )
        }

        if !hasActive || hdr.frameId != currentFrameId {
            hasActive = true
            currentFrameId = hdr.frameId
            totalChunks = Int(hdr.totalChunks)
            receivedCount = 0
            chunks = Array(repeating: nil, count: totalChunks)
            currentFlags = hdr.flags
            currentPoseSeq = hdr.poseSeq
            currentTimestampNs = hdr.timestampNs
        }

        let idx = Int(hdr.chunkIdx)
        guard totalChunks == Int(hdr.totalChunks), idx < totalChunks, chunks[idx] == nil else {
            return nil
        }

        chunks[idx] = Data(packet[start..<end])
        receivedCount += 1

        if receivedCount == totalChunks {
            var totalBytes = 0
            for c in chunks { totalBytes += c?.count ?? 0 }
            var full = Data(capacity: totalBytes)
            for c in chunks {
                if let c { full.append(c) }
            }
            hasActive = false
            chunks.removeAll(keepingCapacity: true)
            lastCompletedFrameId = hdr.frameId
            hasCompleted = true
            return AssembledFrame(
                frameId: hdr.frameId,
                flags: currentFlags,
                poseSeq: currentPoseSeq,
                timestampNs: currentTimestampNs,
                data: full
            )
        }
        return nil
    }
}
