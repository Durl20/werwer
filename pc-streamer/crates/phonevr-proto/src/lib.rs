//! Zero-allocation binary wire protocol for PhoneVR.
//!
//! Designed for ultra-low-latency UDP / USB-ADB transport without IP fragmentation:
//! - Max packet payload is bounded to fit within a 1400-byte UDP datagram.
//! - IMU pose packets carry quaternion + angular velocity for prediction & phone-side ATW.
//! - Video chunks echo `pose_seq` so the phone knows the exact orientation each frame was rendered for.

pub const MAGIC: [u8; 4] = *b"PVR1";
pub const MAX_UDP_PAYLOAD: usize = 1360;
pub const VIDEO_CHUNK_HEADER_SIZE: usize = 29;
pub const MAX_CHUNK_DATA: usize = MAX_UDP_PAYLOAD - VIDEO_CHUNK_HEADER_SIZE;

pub const DEFAULT_VIDEO_PORT: u16 = 9943;
pub const DEFAULT_CONTROL_PORT: u16 = 9944;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketType {
    ImuPose = 0x01,
    ClientConfig = 0x02,
    TimingFeedback = 0x03,
    RequestIdr = 0x04,
    Pose6Dof = 0x05,
    VideoChunk = 0x10,
    ServerAck = 0x11,
}

impl TryFrom<u8> for PacketType {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::ImuPose),
            0x02 => Ok(Self::ClientConfig),
            0x03 => Ok(Self::TimingFeedback),
            0x04 => Ok(Self::RequestIdr),
            0x05 => Ok(Self::Pose6Dof),
            0x10 => Ok(Self::VideoChunk),
            0x11 => Ok(Self::ServerAck),
            _ => Err(ProtoError::UnknownPacketType(value)),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264 = 0,
    Hevc = 1,
}

impl TryFrom<u8> for VideoCodec {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::H264),
            1 => Ok(Self::Hevc),
            _ => Err(ProtoError::InvalidField("codec")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtoError {
    TooShort,
    BadMagic,
    UnknownPacketType(u8),
    InvalidField(&'static str),
}

/// Phone -> PC: High-frequency IMU orientation & angular velocity (500-1000 Hz).
/// Wire size: 4 (magic) + 1 (type) + 4 (seq) + 8 (ts_ns) + 16 (quat) + 12 (ang_vel) + 12 (accel) = 57 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImuPosePacket {
    pub seq: u32,
    pub timestamp_ns: u64,
    /// Orientation quaternion [x, y, z, w] in OpenVR right-handed coordinates.
    pub quat: [f32; 4],
    /// Angular velocity [wx, wy, wz] in rad/s.
    pub angular_vel: [f32; 3],
    /// Linear acceleration [ax, ay, az] in m/s^2.
    pub linear_accel: [f32; 3],
}

impl ImuPosePacket {
    pub const WIRE_SIZE: usize = 57;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = PacketType::ImuPose as u8;
        out[5..9].copy_from_slice(&self.seq.to_le_bytes());
        out[9..17].copy_from_slice(&self.timestamp_ns.to_le_bytes());
        let mut offset = 17;
        for v in self.quat {
            out[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        for v in self.angular_vel {
            out[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        for v in self.linear_accel {
            out[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
            offset += 4;
        }
        Ok(Self::WIRE_SIZE)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        if data.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        if data[0..4] != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        if data[4] != PacketType::ImuPose as u8 && data[4] != PacketType::Pose6Dof as u8 {
            return Err(ProtoError::UnknownPacketType(data[4]));
        }
        let seq = u32::from_le_bytes(data[5..9].try_into().unwrap());
        let timestamp_ns = u64::from_le_bytes(data[9..17].try_into().unwrap());
        let quat = [
            read_f32(data, 17),
            read_f32(data, 21),
            read_f32(data, 25),
            read_f32(data, 29),
        ];
        let angular_vel = [
            read_f32(data, 33),
            read_f32(data, 37),
            read_f32(data, 41),
        ];
        let linear_accel = [
            read_f32(data, 45),
            read_f32(data, 49),
            read_f32(data, 53),
        ];
        Ok(Self {
            seq,
            timestamp_ns,
            quat,
            angular_vel,
            linear_accel,
        })
    }
}

/// Phone -> PC: Display capabilities & stream preferences.
/// Wire size: 28 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClientConfigPacket {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub ipd_mm: f32,
    pub codec: VideoCodec,
    pub target_bitrate_kbps: u32,
    pub video_port: u16,
}

impl ClientConfigPacket {
    pub const WIRE_SIZE: usize = 22;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = PacketType::ClientConfig as u8;
        out[5..7].copy_from_slice(&self.width.to_le_bytes());
        out[7..9].copy_from_slice(&self.height.to_le_bytes());
        out[9..11].copy_from_slice(&self.refresh_hz.to_le_bytes());
        out[11..15].copy_from_slice(&self.ipd_mm.to_le_bytes());
        out[15] = self.codec as u8;
        out[16..20].copy_from_slice(&self.target_bitrate_kbps.to_le_bytes());
        out[20..22].copy_from_slice(&self.video_port.to_le_bytes());
        Ok(Self::WIRE_SIZE)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        if data.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        if data[0..4] != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        if data[4] != PacketType::ClientConfig as u8 {
            return Err(ProtoError::UnknownPacketType(data[4]));
        }
        Ok(Self {
            width: u16::from_le_bytes(data[5..7].try_into().unwrap()),
            height: u16::from_le_bytes(data[7..9].try_into().unwrap()),
            refresh_hz: u16::from_le_bytes(data[9..11].try_into().unwrap()),
            ipd_mm: read_f32(data, 11),
            codec: VideoCodec::try_from(data[15])?,
            target_bitrate_kbps: u32::from_le_bytes(data[16..20].try_into().unwrap()),
            video_port: u16::from_le_bytes(data[20..22].try_into().unwrap()),
        })
    }
}

/// Phone -> PC: Latency and packet loss telemetry for adaptive bitrate & pacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimingFeedbackPacket {
    pub last_rendered_frame_id: u32,
    pub decode_time_us: u32,
    pub render_time_us: u32,
    pub dropped_frames: u16,
    pub queue_depth: u8,
}

impl TimingFeedbackPacket {
    pub const WIRE_SIZE: usize = 20;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = PacketType::TimingFeedback as u8;
        out[5..9].copy_from_slice(&self.last_rendered_frame_id.to_le_bytes());
        out[9..13].copy_from_slice(&self.decode_time_us.to_le_bytes());
        out[13..17].copy_from_slice(&self.render_time_us.to_le_bytes());
        out[17..19].copy_from_slice(&self.dropped_frames.to_le_bytes());
        out[19] = self.queue_depth;
        Ok(Self::WIRE_SIZE)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        if data.len() < Self::WIRE_SIZE {
            return Err(ProtoError::TooShort);
        }
        if data[0..4] != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        if data[4] != PacketType::TimingFeedback as u8 {
            return Err(ProtoError::UnknownPacketType(data[4]));
        }
        Ok(Self {
            last_rendered_frame_id: u32::from_le_bytes(data[5..9].try_into().unwrap()),
            decode_time_us: u32::from_le_bytes(data[9..13].try_into().unwrap()),
            render_time_us: u32::from_le_bytes(data[13..17].try_into().unwrap()),
            dropped_frames: u16::from_le_bytes(data[17..19].try_into().unwrap()),
            queue_depth: data[19],
        })
    }
}

/// PC -> Phone: Video NAL chunk header (29 bytes).
/// Flags bit 0: 1 = IDR keyframe, bit 1: 1 = HEVC / 0 = H264, bit 2: 1 = CodecConfig (SPS/PPS/VPS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoChunkHeader {
    pub frame_id: u32,
    pub chunk_idx: u16,
    pub total_chunks: u16,
    pub flags: u8,
    pub pose_seq: u32,
    pub timestamp_ns: u64,
    pub payload_len: u16,
}

impl VideoChunkHeader {
    pub const FLAG_IDR: u8 = 0x01;
    pub const FLAG_HEVC: u8 = 0x02;
    pub const FLAG_CODEC_CONFIG: u8 = 0x04;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        if out.len() < VIDEO_CHUNK_HEADER_SIZE {
            return Err(ProtoError::TooShort);
        }
        out[0..4].copy_from_slice(&MAGIC);
        out[4] = PacketType::VideoChunk as u8;
        out[5..9].copy_from_slice(&self.frame_id.to_le_bytes());
        out[9..11].copy_from_slice(&self.chunk_idx.to_le_bytes());
        out[11..13].copy_from_slice(&self.total_chunks.to_le_bytes());
        out[13] = self.flags;
        out[14..18].copy_from_slice(&self.pose_seq.to_le_bytes());
        out[18..26].copy_from_slice(&self.timestamp_ns.to_le_bytes());
        out[26..28].copy_from_slice(&self.payload_len.to_le_bytes());
        out[28] = 0; // reserved
        Ok(VIDEO_CHUNK_HEADER_SIZE)
    }

    pub fn decode(data: &[u8]) -> Result<Self, ProtoError> {
        if data.len() < VIDEO_CHUNK_HEADER_SIZE {
            return Err(ProtoError::TooShort);
        }
        if data[0..4] != MAGIC {
            return Err(ProtoError::BadMagic);
        }
        if data[4] != PacketType::VideoChunk as u8 {
            return Err(ProtoError::UnknownPacketType(data[4]));
        }
        let total_chunks = u16::from_le_bytes(data[11..13].try_into().unwrap());
        let chunk_idx = u16::from_le_bytes(data[9..11].try_into().unwrap());
        let payload_len = u16::from_le_bytes(data[26..28].try_into().unwrap());
        if total_chunks == 0
            || chunk_idx >= total_chunks
            || VIDEO_CHUNK_HEADER_SIZE + payload_len as usize > data.len()
        {
            return Err(ProtoError::InvalidField("chunk_bounds"));
        }
        Ok(Self {
            frame_id: u32::from_le_bytes(data[5..9].try_into().unwrap()),
            chunk_idx,
            total_chunks,
            flags: data[13],
            pose_seq: u32::from_le_bytes(data[14..18].try_into().unwrap()),
            timestamp_ns: u64::from_le_bytes(data[18..26].try_into().unwrap()),
            payload_len,
        })
    }
}

/// Splits an encoded Annex-B frame into MTU-safe UDP datagrams and invokes `emit` for each datagram.
pub fn chunk_video_frame<F>(
    frame_id: u32,
    flags: u8,
    pose_seq: u32,
    timestamp_ns: u64,
    payload: &[u8],
    mut emit: F,
) where
    F: FnMut(&[u8]),
{
    if payload.is_empty() {
        return;
    }
    let chunk_count = payload.len().div_ceil(MAX_CHUNK_DATA);
    if chunk_count > u16::MAX as usize {
        return;
    }
    let total_chunks = chunk_count as u16;
    let mut buf = [0u8; MAX_UDP_PAYLOAD];

    for (idx, chunk) in payload.chunks(MAX_CHUNK_DATA).enumerate() {
        let hdr = VideoChunkHeader {
            frame_id,
            chunk_idx: idx as u16,
            total_chunks,
            flags,
            pose_seq,
            timestamp_ns,
            payload_len: chunk.len() as u16,
        };
        hdr.encode(&mut buf).expect("buffer size is MAX_UDP_PAYLOAD");
        buf[VIDEO_CHUNK_HEADER_SIZE..VIDEO_CHUNK_HEADER_SIZE + chunk.len()].copy_from_slice(chunk);
        emit(&buf[..VIDEO_CHUNK_HEADER_SIZE + chunk.len()]);
    }
}

/// Predicts orientation quaternion forward by `dt_sec` using angular velocity (rad/s).
/// Used to compensate for pipeline latency (motion-to-photon).
pub fn predict_quaternion(q: [f32; 4], ang_vel: [f32; 3], dt_sec: f32) -> [f32; 4] {
    let wx = ang_vel[0];
    let wy = ang_vel[1];
    let wz = ang_vel[2];
    let speed = (wx * wx + wy * wy + wz * wz).sqrt();
    if !speed.is_finite() || !dt_sec.is_finite() || speed < 1e-5 || dt_sec.abs() < 1e-6 {
        return normalize_quat(q);
    }

    let half_angle = 0.5 * speed * dt_sec;
    let s = half_angle.sin() / speed;
    let dq = [wx * s, wy * s, wz * s, half_angle.cos()];
    // q_pred = q * dq
    normalize_quat(quat_mul(q, dq))
}

#[inline]
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

#[inline]
pub fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !norm.is_finite() || norm < 1e-6 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]
    }
}

#[inline]
fn read_f32(data: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_imu_pose() {
        let pkt = ImuPosePacket {
            seq: 42,
            timestamp_ns: 123_456_789,
            quat: [0.0, 0.7071, 0.0, 0.7071],
            angular_vel: [0.1, -0.2, 0.3],
            linear_accel: [0.0, 9.81, 0.0],
        };
        let mut buf = [0u8; 64];
        let len = pkt.encode(&mut buf).unwrap();
        assert_eq!(len, ImuPosePacket::WIRE_SIZE);
        let decoded = ImuPosePacket::decode(&buf[..len]).unwrap();
        assert_eq!(pkt, decoded);
    }

    #[test]
    fn roundtrip_client_config() {
        let cfg = ClientConfigPacket {
            width: 2880,
            height: 1440,
            refresh_hz: 120,
            ipd_mm: 63.5,
            codec: VideoCodec::Hevc,
            target_bitrate_kbps: 60_000,
            video_port: 9943,
        };
        let mut buf = [0u8; 32];
        let len = cfg.encode(&mut buf).unwrap();
        assert_eq!(len, ClientConfigPacket::WIRE_SIZE);
        let decoded = ClientConfigPacket::decode(&buf[..len]).unwrap();
        assert_eq!(cfg, decoded);
    }

    #[test]
    fn chunking_splits_large_frame_within_mtu() {
        let payload = vec![0xABu8; 4000];
        let mut chunks = Vec::new();
        chunk_video_frame(
            7,
            VideoChunkHeader::FLAG_IDR | VideoChunkHeader::FLAG_HEVC,
            99,
            555_000,
            &payload,
            |dgram| {
                assert!(dgram.len() <= MAX_UDP_PAYLOAD);
                let hdr = VideoChunkHeader::decode(dgram).unwrap();
                assert_eq!(hdr.frame_id, 7);
                assert_eq!(hdr.pose_seq, 99);
                chunks.push((hdr, dgram[VIDEO_CHUNK_HEADER_SIZE..].to_vec()));
            },
        );
        assert_eq!(chunks.len(), 4);
        let reassembled: Vec<u8> = chunks.into_iter().flat_map(|(_, b)| b).collect();
        assert_eq!(reassembled, payload);
    }

    #[test]
    fn quaternion_prediction_rotates_around_axis() {
        let q = [0.0, 0.0, 0.0, 1.0];
        // 1 rad/s around Y for 0.1s => 0.1 rad => sin(0.05) ~ 0.04998
        let pred = predict_quaternion(q, [0.0, 1.0, 0.0], 0.1);
        assert!((pred[1] - 0.05_f32.sin()).abs() < 1e-4);
        assert!((pred[3] - 0.05_f32.cos()).abs() < 1e-4);
    }
}
