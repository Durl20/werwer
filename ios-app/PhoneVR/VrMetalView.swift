import CoreVideo
import MetalKit
import Network
import SwiftUI
import UIKit
import simd

struct VrUniforms {
    var eyeOffset: Float
    var timewarpOffset: SIMD2<Float>
}

struct VrMetalView: UIViewRepresentable {
    let host: String
    let useHevc: Bool
    let refreshHz: Int
    let useUsbOnly: Bool
    let use6Dof: Bool

    func makeCoordinator() -> Coordinator {
        Coordinator(host: host, useHevc: useHevc, refreshHz: refreshHz, useUsbOnly: useUsbOnly, use6Dof: use6Dof)
    }

    func makeUIView(context: Context) -> MTKView {
        let view = MTKView()
        guard let dev = MTLCreateSystemDefaultDevice() else {
            return view
        }
        view.device = dev
        view.colorPixelFormat = .bgra8Unorm
        view.preferredFramesPerSecond = refreshHz
        view.isPaused = false
        view.enableSetNeedsDisplay = false
        view.delegate = context.coordinator
        context.coordinator.setup(device: dev)

        let doubleTap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.handleDoubleTap))
        doubleTap.numberOfTapsRequired = 2
        view.addGestureRecognizer(doubleTap)
        return view
    }

    func updateUIView(_ uiView: MTKView, context: Context) {}

    final class Coordinator: NSObject, MTKViewDelegate {
        private let host: String
        private let useHevc: Bool
        private let refreshHz: Int
        private let useUsbOnly: Bool
        private let use6Dof: Bool

        private var commandQueue: MTLCommandQueue?
        private var pipelineState: MTLRenderPipelineState?
        private var textureCache: CVMetalTextureCache?

        private var imuTracker: ImuTracker?
        private var decoder: VideoDecoder?
        private var udpListener: NWListener?
        private var usbListener: NWListener?
        private var activeConnections: [NWConnection] = []
        private let netQueue = DispatchQueue(label: "com.phonevr.rx", qos: .userInteractive)

        private let pbLock = NSLock()
        private var latestPixelBuffer: CVPixelBuffer?
        private var latestPoseSeq: UInt32 = 0

        init(host: String, useHevc: Bool, refreshHz: Int, useUsbOnly: Bool, use6Dof: Bool) {
            self.host = host
            self.useHevc = useHevc
            self.refreshHz = refreshHz
            self.useUsbOnly = useUsbOnly
            self.use6Dof = use6Dof
        }

        func setup(device: MTLDevice) {
            commandQueue = device.makeCommandQueue()
            CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &textureCache)

            if let library = device.makeDefaultLibrary(),
               let vs = library.makeFunction(name: "vrVertexShader"),
               let fs = library.makeFunction(name: "vrFragmentShader") {
                let desc = MTLRenderPipelineDescriptor()
                desc.vertexFunction = vs
                desc.fragmentFunction = fs
                desc.colorAttachments[0].pixelFormat = .bgra8Unorm
                pipelineState = try? device.makeRenderPipelineState(descriptor: desc)
            }

            let tracker = ImuTracker(
                host: host,
                port: PhoneVRProtocol.defaultControlPort,
                useUsbOnly: useUsbOnly,
                use6Dof: use6Dof
            )
            tracker.start()
            tracker.sendClientConfig(
                width: 2880,
                height: 1440,
                refreshHz: UInt16(refreshHz),
                hevc: useHevc
            )
            imuTracker = tracker

            decoder = VideoDecoder(isHevc: useHevc) { [weak self] pb, poseSeq in
                guard let self else { return }
                self.pbLock.lock()
                self.latestPixelBuffer = pb
                self.latestPoseSeq = poseSeq
                self.pbLock.unlock()
            }

            if !useUsbOnly {
                startUdpVideoReceiver()
            }
            startUsbTcpReceiver()
        }

        private func startUdpVideoReceiver() {
            guard let port = NWEndpoint.Port(rawValue: PhoneVRProtocol.defaultVideoPort) else { return }
            let params = NWParameters.udp
            params.serviceClass = .interactiveVideo
            udpListener = try? NWListener(using: params, on: port)
            let reassembler = FrameReassembler()

            udpListener?.newConnectionHandler = { [weak self] conn in
                guard let self else {
                    conn.cancel()
                    return
                }
                self.activeConnections.append(conn)
                conn.start(queue: self.netQueue)
                func receiveNext() {
                    conn.receiveMessage { [weak self] data, _, _, error in
                        guard let self else { return }
                        if let data, let hdr = PhoneVRProtocol.decodeVideoChunkHeader(data) {
                            if let frame = reassembler.pushChunk(hdr, packet: data) {
                                self.decoder?.submitAnnexBFrame(frame.data, poseSeq: frame.poseSeq)
                            }
                        }
                        if error == nil {
                            receiveNext()
                        } else {
                            conn.cancel()
                            self.netQueue.async { [weak self] in
                                self?.activeConnections.removeAll { $0 === conn }
                            }
                        }
                    }
                }
                receiveNext()
            }
            udpListener?.start(queue: netQueue)
        }

        private func startUsbTcpReceiver() {
            guard let port = NWEndpoint.Port(rawValue: PhoneVRProtocol.defaultUsbPort) else { return }
            let tcpOpts = NWProtocolTCP.Options()
            tcpOpts.noDelay = true
            let params = NWParameters(tls: nil, tcp: tcpOpts)
            usbListener = try? NWListener(using: params, on: port)

            usbListener?.newConnectionHandler = { [weak self] conn in
                guard let self else {
                    conn.cancel()
                    return
                }
                self.activeConnections.append(conn)
                conn.start(queue: self.netQueue)
                self.imuTracker?.attachUsbConnection(conn)

                func readExact(_ length: Int, completion: @escaping (Data?) -> Void) {
                    conn.receive(minimumIncompleteLength: length, maximumLength: length) { data, _, isComplete, error in
                        if let data, data.count == length, error == nil {
                            completion(data)
                        } else if isComplete || error != nil {
                            completion(nil)
                        } else {
                            completion(nil)
                        }
                    }
                }

                func readNextFrame() {
                    readExact(4) { [weak self] lenData in
                        guard let self, let lenData else {
                            self?.imuTracker?.attachUsbConnection(nil)
                            conn.cancel()
                            self?.netQueue.async {
                                self?.activeConnections.removeAll { $0 === conn }
                            }
                            return
                        }
                        let pktLen = Int(lenData.withUnsafeBytes {
                            UInt32($0[0]) | (UInt32($0[1]) << 8) | (UInt32($0[2]) << 16) | (UInt32($0[3]) << 24)
                        })
                        guard pktLen >= PhoneVRProtocol.videoChunkHeaderSize, pktLen <= 4 * 1024 * 1024 else {
                            self.imuTracker?.attachUsbConnection(nil)
                            conn.cancel()
                            return
                        }
                        readExact(pktLen) { [weak self] pktData in
                            guard let self, let pktData else {
                                self?.imuTracker?.attachUsbConnection(nil)
                                conn.cancel()
                                return
                            }
                            let hdr = pktData.withUnsafeBytes { raw -> UInt32 in
                                let b = raw.baseAddress!.assumingMemoryBound(to: UInt8.self)
                                return UInt32(b[14]) | (UInt32(b[15]) << 8) | (UInt32(b[16]) << 16) | (UInt32(b[17]) << 24)
                            }
                            let au = Data(pktData.dropFirst(PhoneVRProtocol.videoChunkHeaderSize))
                            self.decoder?.submitAnnexBFrame(au, poseSeq: hdr)
                            readNextFrame()
                        }
                    }
                }
                readNextFrame()
            }
            usbListener?.start(queue: netQueue)
        }

        @objc func handleDoubleTap() {
            imuTracker?.recenter()
        }

        func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

        func draw(in view: MTKView) {
            pbLock.lock()
            let pb = latestPixelBuffer
            let poseSeq = latestPoseSeq
            pbLock.unlock()

            var cvTex: CVMetalTexture?
            var metalTex: MTLTexture?
            if let pb, let textureCache {
                let w = CVPixelBufferGetWidth(pb)
                let h = CVPixelBufferGetHeight(pb)
                let status = CVMetalTextureCacheCreateTextureFromImage(
                    kCFAllocatorDefault, textureCache, pb, nil,
                    .bgra8Unorm, w, h, 0, &cvTex
                )
                if status == kCVReturnSuccess, let cvTex {
                    metalTex = CVMetalTextureGetTexture(cvTex)
                }
            }

            guard let tex = metalTex,
                  let pipelineState,
                  let commandQueue,
                  let drawable = view.currentDrawable,
                  let rpd = view.currentRenderPassDescriptor else { return }

            let frameQuat = imuTracker?.poseForSeq(poseSeq) ?? SIMD4<Float>(0, 0, 0, 1)
            let nowQuat = imuTracker?.currentQuat() ?? SIMD4<Float>(0, 0, 0, 1)
            let atw = computeDeltaShift(from: frameQuat, to: nowQuat)

            rpd.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1)
            rpd.colorAttachments[0].loadAction = .clear

            guard let cmdBuf = commandQueue.makeCommandBuffer(),
                  let enc = cmdBuf.makeRenderCommandEncoder(descriptor: rpd) else { return }

            enc.setRenderPipelineState(pipelineState)
            enc.setFragmentTexture(tex, index: 0)

            let halfW = Double(view.drawableSize.width) / 2.0
            let fullH = Double(view.drawableSize.height)

            enc.setViewport(MTLViewport(originX: 0, originY: 0, width: halfW, height: fullH, znear: 0, zfar: 1))
            var uLeft = VrUniforms(eyeOffset: 0.0, timewarpOffset: atw)
            enc.setFragmentBytes(&uLeft, length: MemoryLayout<VrUniforms>.stride, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

            enc.setViewport(MTLViewport(originX: halfW, originY: 0, width: halfW, height: fullH, znear: 0, zfar: 1))
            var uRight = VrUniforms(eyeOffset: 0.5, timewarpOffset: atw)
            enc.setFragmentBytes(&uRight, length: MemoryLayout<VrUniforms>.stride, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

            enc.endEncoding()
            let retainedTex = cvTex
            cmdBuf.addCompletedHandler { _ in
                _ = retainedTex
            }
            cmdBuf.present(drawable)
            cmdBuf.commit()
        }

        private func computeDeltaShift(from qFrom: SIMD4<Float>, to qTo: SIMD4<Float>) -> SIMD2<Float> {
            let ix = -qFrom.x, iy = -qFrom.y, iz = -qFrom.z, iw = qFrom.w
            let dx = iw * qTo.x + ix * qTo.w + iy * qTo.z - iz * qTo.y
            let dy = iw * qTo.y - ix * qTo.z + iy * qTo.w + iz * qTo.x
            return SIMD2<Float>(
                max(-0.08, min(0.08, -dy * 0.45)),
                max(-0.08, min(0.08, -dx * 0.45))
            )
        }

        deinit {
            imuTracker?.stop()
            udpListener?.cancel()
            usbListener?.cancel()
            for conn in activeConnections {
                conn.cancel()
            }
            activeConnections.removeAll()
        }
    }
}
