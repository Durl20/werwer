import CoreMedia
import Foundation
import VideoToolbox

final class VideoDecoder {
    private let decodeQueue = DispatchQueue(label: "com.phonevr.videodecoder", qos: .userInteractive)
    private var session: VTDecompressionSession?
    private var formatDesc: CMVideoFormatDescription?
    private let isHevc: Bool
    private let onFrame: (CVPixelBuffer, UInt32) -> Void

    private var vps: Data?
    private var sps: Data?
    private var pps: Data?
    private var paramsDirty = false

    init(isHevc: Bool, onFrame: @escaping (CVPixelBuffer, UInt32) -> Void) {
        self.isHevc = isHevc
        self.onFrame = onFrame
    }

    func submitAnnexBFrame(_ data: Data, poseSeq: UInt32) {
        decodeQueue.async { [weak self] in
            self?.decodeSync(data, poseSeq: poseSeq)
        }
    }

    private func decodeSync(_ data: Data, poseSeq: UInt32) {
        let nals = splitAnnexBNals(data)
        var sliceNals: [Data] = []

        for nal in nals {
            guard !nal.isEmpty else { continue }
            if isHevc {
                guard nal.count >= 2 else { continue }
                let nalType = (nal[0] >> 1) & 0x3F
                switch nalType {
                case 32:
                    if vps != nal { vps = nal; paramsDirty = true }
                case 33:
                    if sps != nal { sps = nal; paramsDirty = true }
                case 34:
                    if pps != nal { pps = nal; paramsDirty = true }
                case 0...31:
                    sliceNals.append(nal)
                default:
                    break // Skip AUD/SEI/EOS
                }
            } else {
                let nalType = nal[0] & 0x1F
                switch nalType {
                case 7:
                    if sps != nal { sps = nal; paramsDirty = true }
                case 8:
                    if pps != nal { pps = nal; paramsDirty = true }
                case 1...5:
                    sliceNals.append(nal)
                default:
                    break // Skip AUD/SEI/EOS
                }
            }
        }

        ensureSession()
        guard let session, let formatDesc, !sliceNals.isEmpty else { return }

        var totalBytes = 0
        for nal in sliceNals { totalBytes += 4 + nal.count }
        var avccData = Data(capacity: totalBytes)
        for nal in sliceNals {
            var lenBE = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &lenBE) { avccData.append(contentsOf: $0) }
            avccData.append(nal)
        }

        var blockBuffer: CMBlockBuffer?
        let count = avccData.count
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: count,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &blockBuffer
        )
        guard createStatus == noErr, let bb = blockBuffer else { return }

        let replaceStatus = avccData.withUnsafeBytes { rawBuf -> OSStatus in
            guard let base = rawBuf.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                destinationBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: count
            )
        }
        guard replaceStatus == noErr else { return }

        var sampleBuffer: CMSampleBuffer?
        var sampleSize = count
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: formatDesc,
            sampleCount: 1,
            sampleTimingEntryCount: 0,
            sampleTimingArray: nil,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let sb = sampleBuffer else { return }

        let flags: VTDecodeFrameFlags = [._EnableAsynchronousDecompression]
        var infoFlags = VTDecodeInfoFlags()
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sb,
            flags: flags,
            infoFlagsOut: &infoFlags
        ) { [weak self] status, _, imageBuffer, _, _ in
            if status == noErr, let pb = imageBuffer {
                self?.onFrame(pb, poseSeq)
            }
        }

        if decodeStatus == kVTInvalidSessionErr {
            VTDecompressionSessionInvalidate(session)
            self.session = nil
            self.paramsDirty = true
        }
    }

    private func ensureSession() {
        if session != nil && !paramsDirty { return }
        guard let sps, let pps else { return }

        var desc: CMFormatDescription?
        let status: OSStatus
        if isHevc {
            guard let vps else { return }
            status = vps.withUnsafeBytes { vBuf in
                sps.withUnsafeBytes { sBuf in
                    pps.withUnsafeBytes { pBuf in
                        let ptrs: [UnsafePointer<UInt8>] = [
                            vBuf.baseAddress!.assumingMemoryBound(to: UInt8.self),
                            sBuf.baseAddress!.assumingMemoryBound(to: UInt8.self),
                            pBuf.baseAddress!.assumingMemoryBound(to: UInt8.self),
                        ]
                        let sizes = [vps.count, sps.count, pps.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: ptrs,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &desc
                        )
                    }
                }
            }
        } else {
            status = sps.withUnsafeBytes { sBuf in
                pps.withUnsafeBytes { pBuf in
                    let ptrs: [UnsafePointer<UInt8>] = [
                        sBuf.baseAddress!.assumingMemoryBound(to: UInt8.self),
                        pBuf.baseAddress!.assumingMemoryBound(to: UInt8.self),
                    ]
                    let sizes = [sps.count, pps.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &desc
                    )
                }
            }
        }

        guard status == noErr, let newDesc = desc else { return }
        paramsDirty = false

        if let existing = session, VTDecompressionSessionCanAcceptFormatDescription(existing, formatDescription: newDesc) {
            self.formatDesc = newDesc
            return
        }

        if let existing = session {
            VTDecompressionSessionWaitForAsynchronousFrames(existing)
            VTDecompressionSessionInvalidate(existing)
            session = nil
        }

        let attrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            kCVPixelBufferMetalCompatibilityKey as String: true,
        ]
        var sess: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: newDesc,
            decoderSpecification: nil,
            imageBufferAttributes: attrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &sess
        )
        if createStatus == noErr, let sess {
            VTSessionSetProperty(sess, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            self.formatDesc = newDesc
            self.session = sess
        }
    }

    private func splitAnnexBNals(_ data: Data) -> [Data] {
        var result: [Data] = []
        data.withUnsafeBytes { raw in
            guard let bytes = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            let count = raw.count
            var i = 0
            var nalStart = -1

            while i + 3 <= count {
                let is4 = i + 4 <= count && bytes[i] == 0 && bytes[i+1] == 0 && bytes[i+2] == 0 && bytes[i+3] == 1
                let is3 = bytes[i] == 0 && bytes[i+1] == 0 && bytes[i+2] == 1
                if is4 || is3 {
                    if nalStart >= 0 && i > nalStart {
                        result.append(Data(bytes: bytes + nalStart, count: i - nalStart))
                    }
                    i += is4 ? 4 : 3
                    nalStart = i
                    continue
                }
                i += 1
            }
            if nalStart >= 0 && nalStart < count {
                result.append(Data(bytes: bytes + nalStart, count: count - nalStart))
            }
        }
        return result
    }

    deinit {
        if let session {
            VTDecompressionSessionWaitForAsynchronousFrames(session)
            VTDecompressionSessionInvalidate(session)
        }
    }
}
