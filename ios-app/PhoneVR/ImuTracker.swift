import CoreMotion
import Foundation
import Network
import simd

final class ImuTracker {
    private let motionManager = CMMotionManager()
    private let queue = OperationQueue()
    private let netQueue = DispatchQueue(label: "com.phonevr.imu.net", qos: .userInteractive)
    private var connection: NWConnection?
    private var isReady = false

    private var seq: UInt32 = 1
    private let lock = NSLock()
    private var latestQuat = SIMD4<Float>(0, 0, 0, 1)
    private var rawQuat = SIMD4<Float>(0, 0, 0, 1)
    private var yawOffsetRad: Float = 0
    private var hasInitialYaw = false
    private var hasFirstSample = false

    private let ringSize = 256
    private var poseRing = Array(repeating: SIMD4<Float>(0, 0, 0, 1), count: 256)
    private var seqRing = Array(repeating: UInt32(0), count: 256)

    private var pendingConfig: Data?

    init(host: String, port: UInt16) {
        queue.name = "com.phonevr.imu"
        queue.qualityOfService = .userInteractive
        queue.maxConcurrentOperationCount = 1

        if let nwPort = NWEndpoint.Port(rawValue: port) {
            let params = NWParameters.udp
            params.serviceClass = .interactiveVideo
            let conn = NWConnection(host: NWEndpoint.Host(host), port: nwPort, using: params)
            conn.stateUpdateHandler = { [weak self] state in
                guard let self else { return }
                switch state {
                case .ready:
                    self.lock.lock()
                    self.isReady = true
                    let cfg = self.pendingConfig
                    self.lock.unlock()
                    if let cfg {
                        conn.send(content: cfg, completion: .idempotent)
                    }
                case .failed, .cancelled:
                    self.lock.lock()
                    self.isReady = false
                    self.lock.unlock()
                default:
                    break
                }
            }
            conn.start(queue: netQueue)
            lock.lock()
            connection = conn
            lock.unlock()
        }
    }

    func sendClientConfig(width: UInt16, height: UInt16, refreshHz: UInt16, hevc: Bool) {
        let pkt = PhoneVRProtocol.encodeClientConfig(
            width: width,
            height: height,
            refreshHz: refreshHz,
            ipdMm: 63.0,
            hevc: hevc,
            bitrateKbps: 20_000,
            videoPort: PhoneVRProtocol.defaultVideoPort
        )
        lock.lock()
        pendingConfig = pkt
        let ready = isReady
        let conn = connection
        lock.unlock()
        if ready {
            conn?.send(content: pkt, completion: .idempotent)
        }
    }

    func start() {
        guard motionManager.isDeviceMotionAvailable else { return }
        motionManager.deviceMotionUpdateInterval = 1.0 / 120.0
        motionManager.startDeviceMotionUpdates(using: .xArbitraryZVertical, to: queue) { [weak self] motion, _ in
            guard let self, let motion else { return }
            let q = motion.attitude.quaternion

            // Transform CoreMotion Z-up world + LandscapeRight phone into OpenVR Y-up (+X right, +Y up, -Z forward):
            // q_openvr = q_world_from_ref * q_cm * q_dev_from_head
            // where q_world_from_ref = Rx(-90 deg) and q_dev_from_head = Rz(-90 deg)
            let s = Float(0.70710678118)
            let qWorldFromRef = SIMD4<Float>(-s, 0, 0, s)
            let qDevFromHead = SIMD4<Float>(0, 0, -s, s)
            let qCm = SIMD4<Float>(Float(q.x), Float(q.y), Float(q.z), Float(q.w))
            let raw = Self.quatNormalize(Self.quatMul(Self.quatMul(qWorldFromRef, qCm), qDevFromHead))

            // LandscapeRight body-frame angular velocity & linear acceleration
            let rr = motion.rotationRate
            let angVel = SIMD3<Float>(Float(-rr.y), Float(rr.x), Float(rr.z))
            let ua = motion.userAcceleration
            let accel = SIMD3<Float>(Float(-ua.y), Float(ua.x), Float(ua.z)) * 9.81

            self.lock.lock()
            self.rawQuat = raw
            self.hasFirstSample = true
            if !self.hasInitialYaw {
                self.yawOffsetRad = Self.extractYaw(raw)
                self.hasInitialYaw = true
            }
            let quat = Self.quatNormalize(Self.applyYawOffset(raw, yawOffset: -self.yawOffsetRad))
            var curSeq = self.seq
            self.seq &+= 1
            if self.seq == 0 { self.seq = 1 }
            self.latestQuat = quat
            let idx = Int(curSeq) & (self.ringSize - 1)
            self.seqRing[idx] = curSeq
            self.poseRing[idx] = quat
            let ready = self.isReady
            let conn = self.connection
            let cfg = (curSeq % 100 == 0) ? self.pendingConfig : nil
            self.lock.unlock()

            guard ready, let conn else { return }
            if let cfg {
                conn.send(content: cfg, completion: .idempotent)
            }
            let tsNs = motion.timestamp.isFinite && motion.timestamp >= 0
                ? UInt64(motion.timestamp * 1_000_000_000.0) : 0
            let pkt = PhoneVRProtocol.encodeImuPose(
                seq: curSeq,
                timestampNs: tsNs,
                quat: quat,
                angVel: angVel,
                accel: accel
            )
            conn.send(content: pkt, completion: .idempotent)
        }
    }

    func stop() {
        motionManager.stopDeviceMotionUpdates()
        lock.lock()
        isReady = false
        let conn = connection
        connection = nil
        lock.unlock()
        conn?.cancel()
    }

    func recenter() {
        lock.lock()
        if hasFirstSample {
            yawOffsetRad = Self.extractYaw(rawQuat)
            hasInitialYaw = true
            latestQuat = Self.quatNormalize(Self.applyYawOffset(rawQuat, yawOffset: -yawOffsetRad))
        }
        lock.unlock()
    }

    func currentQuat() -> SIMD4<Float> {
        lock.lock()
        defer { lock.unlock() }
        return latestQuat
    }

    func poseForSeq(_ targetSeq: UInt32) -> SIMD4<Float> {
        if targetSeq == 0 {
            return currentQuat()
        }
        lock.lock()
        defer { lock.unlock() }
        let idx = Int(targetSeq) & (ringSize - 1)
        return seqRing[idx] == targetSeq ? poseRing[idx] : latestQuat
    }

    private static func extractYaw(_ q: SIMD4<Float>) -> Float {
        // Forward (-Z) rotated by q projected onto XZ plane
        let fx = -2.0 * (q.x * q.z + q.w * q.y)
        let fz = -(1.0 - 2.0 * (q.x * q.x + q.y * q.y))
        return atan2(-fx, -fz)
    }

    private static func applyYawOffset(_ q: SIMD4<Float>, yawOffset: Float) -> SIMD4<Float> {
        let half = yawOffset * 0.5
        let cy = cos(half)
        let sy = sin(half)
        return quatMul(SIMD4<Float>(0, sy, 0, cy), q)
    }

    private static func quatMul(_ a: SIMD4<Float>, _ b: SIMD4<Float>) -> SIMD4<Float> {
        SIMD4<Float>(
            a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
            a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z
        )
    }

    private static func quatNormalize(_ q: SIMD4<Float>) -> SIMD4<Float> {
        let len = simd_length(q)
        return len > 1e-6 ? q / len : SIMD4<Float>(0, 0, 0, 1)
    }

    deinit {
        stop()
    }
}
