//! PhoneVR PC Streamer: receives high-rate phone IMU over UDP,
//! feeds SteamVR's driver_phonevr via shared memory, and streams low-latency Access Units.

mod encoder;
mod ipc;

use std::io::BufReader;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use phonevr_proto::{
    chunk_video_frame, ClientConfigPacket, ImuPosePacket, PacketType, TimingFeedbackPacket,
    VideoChunkHeader, VideoCodec, DEFAULT_CONTROL_PORT, DEFAULT_VIDEO_PORT,
};

use crate::encoder::{detect_best_encoder, spawn_steamvr_encoder, AnnexBAuSplitter, HardwareEncoder};
use crate::ipc::IpcBridge;

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

struct ServerState {
    client_video_addr: Mutex<Option<SocketAddr>>,
    client_config: Mutex<ClientConfigPacket>,
    config_dirty: AtomicBool,
    latest_pose_seq: AtomicU32,
    imu_packets_rx: AtomicU64,
    video_frames_tx: AtomicU64,
    idr_requested: AtomicBool,
    target_bitrate_kbps: AtomicU32,
    max_cli_bitrate_kbps: u32,
}

fn main() {
    #[cfg(windows)]
    unsafe {
        timeBeginPeriod(1);
    }

    let args: Vec<String> = std::env::args().collect();
    let mut prefer_hevc = true;
    let mut bitrate_kbps: u32 = 20_000;
    let mut control_port: u16 = DEFAULT_CONTROL_PORT;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--h264" => prefer_hevc = false,
            "--hevc" => prefer_hevc = true,
            "--bitrate" if i + 1 < args.len() => {
                bitrate_kbps = args[i + 1].parse().unwrap_or(20_000).clamp(2_000, 150_000);
                i += 1;
            }
            "--port" if i + 1 < args.len() => {
                control_port = args[i + 1].parse().unwrap_or(DEFAULT_CONTROL_PORT);
                i += 1;
            }
            "--help" | "-h" => {
                println!("PhoneVR PC Streamer");
                println!("Usage: phonevr-server [--hevc|--h264] [--bitrate KBPS] [--port PORT]");
                return;
            }
            _ => {}
        }
        i += 1;
    }

    println!("PhoneVR Server starting on UDP port {control_port} (max bitrate {bitrate_kbps} kbps)...");
    let ipc = Arc::new(IpcBridge::open_or_create().expect("Failed to initialize SharedMemory IPC"));

    let encoder = detect_best_encoder(prefer_hevc).unwrap_or(HardwareEncoder::Libx264ZeroLatency);
    println!("Selected video encoder: {:?}", encoder);

    let default_cfg = ClientConfigPacket {
        width: 2880,
        height: 1440,
        refresh_hz: 60,
        ipd_mm: 63.0,
        codec: if encoder.is_hevc() {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        },
        target_bitrate_kbps: bitrate_kbps,
        video_port: DEFAULT_VIDEO_PORT,
    };

    let state = Arc::new(ServerState {
        client_video_addr: Mutex::new(None),
        client_config: Mutex::new(default_cfg),
        config_dirty: AtomicBool::new(false),
        latest_pose_seq: AtomicU32::new(0),
        imu_packets_rx: AtomicU64::new(0),
        video_frames_tx: AtomicU64::new(0),
        idr_requested: AtomicBool::new(false),
        target_bitrate_kbps: AtomicU32::new(bitrate_kbps),
        max_cli_bitrate_kbps: bitrate_kbps,
    });

    let ctrl_sock = UdpSocket::bind(("0.0.0.0", control_port))
        .expect("Failed to bind control UDP socket");
    ctrl_sock
        .set_read_timeout(Some(Duration::from_millis(50)))
        .ok();

    let running = Arc::new(AtomicBool::new(true));
    let start_instant = Instant::now();

    let rx_state = Arc::clone(&state);
    let rx_ipc = Arc::clone(&ipc);
    let rx_running = Arc::clone(&running);
    let rx_handle = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut last_seq_seen: Option<u32> = None;
        while rx_running.load(Ordering::Acquire) {
            let Ok((len, src)) = ctrl_sock.recv_from(&mut buf) else {
                continue;
            };
            if len < 5 || buf[0..4] != phonevr_proto::MAGIC {
                continue;
            }
            let Ok(ptype) = PacketType::try_from(buf[4]) else {
                continue;
            };
            match ptype {
                PacketType::ImuPose => {
                    if let Ok(pose) = ImuPosePacket::decode(&buf[..len]) {
                        // Drop stale out-of-order IMU packets unless sequence wrapped/reset
                        if let Some(prev) = last_seq_seen {
                            let diff = pose.seq.wrapping_sub(prev);
                            if diff == 0 || (diff > 0x8000_0000 && prev.wrapping_sub(pose.seq) < 1000) {
                                continue;
                            }
                        }
                        last_seq_seen = Some(pose.seq);

                        rx_ipc.update_pose(
                            pose.seq as u64,
                            pose.timestamp_ns,
                            pose.quat,
                            pose.angular_vel,
                            pose.linear_accel,
                        );
                        rx_state.latest_pose_seq.store(pose.seq, Ordering::Release);
                        rx_state.imu_packets_rx.fetch_add(1, Ordering::Relaxed);

                        let mut addr_guard = rx_state.client_video_addr.lock().unwrap();
                        if addr_guard.is_none() {
                            let video_addr = SocketAddr::new(src.ip(), DEFAULT_VIDEO_PORT);
                            println!("Phone auto-connected via IMU: {video_addr}");
                            let cfg = *rx_state.client_config.lock().unwrap();
                            rx_ipc.update_client_config(
                                cfg.width as u32,
                                cfg.height as u32,
                                cfg.refresh_hz as f32,
                                cfg.ipd_mm / 1000.0,
                                true,
                            );
                            *addr_guard = Some(video_addr);
                        }
                    }
                }
                PacketType::ClientConfig => {
                    if let Ok(cfg) = ClientConfigPacket::decode(&buf[..len]) {
                        if cfg.width >= 64 && cfg.height >= 64 && cfg.refresh_hz >= 30 && cfg.video_port > 0 {
                            let video_addr = SocketAddr::new(src.ip(), cfg.video_port);
                            let min_br = 2_000.min(rx_state.max_cli_bitrate_kbps);
                            let effective_bitrate = cfg
                                .target_bitrate_kbps
                                .clamp(min_br, rx_state.max_cli_bitrate_kbps);

                            let mut prev_addr_guard = rx_state.client_video_addr.lock().unwrap();
                            let mut prev_cfg_guard = rx_state.client_config.lock().unwrap();
                            let changed = prev_addr_guard.as_ref() != Some(&video_addr)
                                || prev_cfg_guard.width != cfg.width
                                || prev_cfg_guard.height != cfg.height
                                || prev_cfg_guard.refresh_hz != cfg.refresh_hz
                                || prev_cfg_guard.codec != cfg.codec;

                            if changed {
                                last_seq_seen = None;
                                println!(
                                    "Phone connected: {video_addr} | {}x{} @ {}Hz | IPD {:.1}mm | {:?} | {} kbps",
                                    cfg.width, cfg.height, cfg.refresh_hz, cfg.ipd_mm, cfg.codec, effective_bitrate
                                );
                                rx_ipc.update_client_config(
                                    cfg.width as u32,
                                    cfg.height as u32,
                                    cfg.refresh_hz as f32,
                                    cfg.ipd_mm / 1000.0,
                                    true,
                                );
                                *prev_cfg_guard = cfg;
                                rx_state
                                    .target_bitrate_kbps
                                    .store(effective_bitrate, Ordering::Release);
                                *prev_addr_guard = Some(video_addr);
                                rx_state.config_dirty.store(true, Ordering::Release);
                            }
                        }
                    }
                }
                PacketType::TimingFeedback => {
                    if let Ok(fb) = TimingFeedbackPacket::decode(&buf[..len]) {
                        if fb.dropped_frames > 0 || fb.queue_depth > 2 {
                            let cur = rx_state.target_bitrate_kbps.load(Ordering::Acquire);
                            let next = (cur.saturating_mul(9) / 10).max(10_000);
                            rx_state.target_bitrate_kbps.store(next, Ordering::Release);
                        }
                    }
                }
                PacketType::RequestIdr => {
                    rx_state.idr_requested.store(true, Ordering::Release);
                }
                _ => {}
            }
        }
    });

    let stat_state = Arc::clone(&state);
    let stat_running = Arc::clone(&running);
    std::thread::spawn(move || {
        let mut last_imu = 0u64;
        let mut last_vid = 0u64;
        while stat_running.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_secs(2));
            let cur_imu = stat_state.imu_packets_rx.load(Ordering::Relaxed);
            let cur_vid = stat_state.video_frames_tx.load(Ordering::Relaxed);
            let imu_hz = (cur_imu - last_imu) / 2;
            let vid_fps = (cur_vid - last_vid) / 2;
            last_imu = cur_imu;
            last_vid = cur_vid;
            let connected = stat_state.client_video_addr.lock().unwrap().is_some();
            if connected {
                println!(
                    "[Stats] IMU: {imu_hz} Hz | Video: {vid_fps} fps | Bitrate: {} Mbps",
                    stat_state.target_bitrate_kbps.load(Ordering::Relaxed) / 1000
                );
            }
        }
    });

    let video_sock = UdpSocket::bind("0.0.0.0:0").expect("Failed to bind video sender socket");
    let mut frame_id = 1u32;

    while running.load(Ordering::Acquire) {
        let target_addr = *state.client_video_addr.lock().unwrap();
        let Some(addr) = target_addr else {
            // Do NOT steal FrameReady event from phonevr-capture.exe while idle
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };

        let cfg = *state.client_config.lock().unwrap();
        state.config_dirty.store(false, Ordering::Release);
        let active_encoder = detect_best_encoder(cfg.codec == VideoCodec::Hevc)
            .unwrap_or(encoder);
        let bitrate = state.target_bitrate_kbps.load(Ordering::Relaxed);

        match spawn_steamvr_encoder(
            active_encoder,
            cfg.width as u32,
            cfg.height as u32,
            cfg.refresh_hz as u32,
            bitrate,
        ) {
            Ok(mut pipeline) => {
                let stdout = pipeline.encoder.stdout.take().expect("ffmpeg stdout piped");
                let mut reader = BufReader::new(stdout);
                let mut splitter = AnnexBAuSplitter::new(active_encoder.is_hevc());

                while let Ok(Some(au)) = splitter.read_next_au(&mut reader) {
                    if state.config_dirty.load(Ordering::Acquire) {
                        break;
                    }
                    let current_addr = *state.client_video_addr.lock().unwrap();
                    let Some(dst) = current_addr else { break };
                    if dst != addr {
                        break;
                    }

                    let mut flags = if active_encoder.is_hevc() {
                        VideoChunkHeader::FLAG_HEVC
                    } else {
                        0
                    };
                    if is_idr_au(&au, active_encoder.is_hevc()) {
                        flags |= VideoChunkHeader::FLAG_IDR;
                    }

                    let (_, ipc_pose_seq, _, _, _, _) = ipc.snapshot_frame_info();
                    let pose_seq = if ipc_pose_seq != 0 {
                        ipc_pose_seq as u32
                    } else {
                        state.latest_pose_seq.load(Ordering::Acquire)
                    };

                    let ts_ns = start_instant.elapsed().as_nanos() as u64;
                    let mut pkt_idx = 0u32;
                    chunk_video_frame(frame_id, flags, pose_seq, ts_ns, &au, |pkt| {
                        let _ = video_sock.send_to(pkt, dst);
                        pkt_idx += 1;
                        if pkt_idx % 8 == 0 {
                            let spin_until = Instant::now() + Duration::from_micros(30);
                            while Instant::now() < spin_until {
                                std::hint::spin_loop();
                            }
                        }
                    });
                    frame_id = frame_id.wrapping_add(1).max(1);
                    state.video_frames_tx.fetch_add(1, Ordering::Relaxed);
                }
                pipeline.kill();
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => {
                eprintln!("Encoder error (ensure ffmpeg is in PATH): {e}");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }

    running.store(false, Ordering::Release);
    let _ = rx_handle.join();

    #[cfg(windows)]
    unsafe {
        timeEndPeriod(1);
    }
}

fn is_idr_au(au: &[u8], is_hevc: bool) -> bool {
    let mut i = 0;
    while i + 4 <= au.len() {
        let sc_len = if au[i] == 0 && au[i + 1] == 0 {
            if au[i + 2] == 1 {
                3
            } else if i + 4 <= au.len() && au[i + 2] == 0 && au[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };
        if sc_len > 0 {
            let hdr_pos = i + sc_len;
            if hdr_pos < au.len() {
                if is_hevc {
                    let nal_type = (au[hdr_pos] >> 1) & 0x3F;
                    if matches!(nal_type, 16..=21) {
                        return true;
                    }
                } else {
                    let nal_type = au[hdr_pos] & 0x1F;
                    if nal_type == 5 {
                        return true;
                    }
                }
            }
            i = hdr_pos + 1;
        } else {
            i += 1;
        }
    }
    false
}
