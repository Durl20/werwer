//! PhoneVR PC Streamer: receives high-rate phone IMU over UDP or USB (usbmuxd),
//! feeds SteamVR's driver_phonevr via shared memory, and streams low-latency Access Units.

mod encoder;
mod ipc;
mod usbmux;

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use phonevr_proto::{
    chunk_video_frame, ClientConfigPacket, ImuPosePacket, PacketType, TimingFeedbackPacket,
    VideoChunkHeader, VideoCodec, DEFAULT_CONTROL_PORT, DEFAULT_VIDEO_PORT, VIDEO_CHUNK_HEADER_SIZE,
};

use crate::encoder::{detect_best_encoder, spawn_steamvr_encoder, AnnexBAuSplitter, HardwareEncoder};
use crate::ipc::IpcBridge;

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

#[derive(Clone)]
enum VideoTransport {
    Udp(SocketAddr),
    UsbTcp(u64),
}

impl PartialEq for VideoTransport {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Udp(a), Self::Udp(b)) => a == b,
            (Self::UsbTcp(a), Self::UsbTcp(b)) => a == b,
            _ => false,
        }
    }
}

struct ServerState {
    client_transport: Mutex<Option<VideoTransport>>,
    usb_tx: Mutex<Option<TcpStream>>,
    client_config: Mutex<ClientConfigPacket>,
    config_dirty: AtomicBool,
    latest_pose_seq: AtomicU32,
    imu_packets_rx: AtomicU64,
    video_frames_tx: AtomicU64,
    idr_requested: AtomicBool,
    target_bitrate_kbps: AtomicU32,
    max_cli_bitrate_kbps: u32,
}

fn handle_incoming_packet(
    buf: &[u8],
    src_ip: Option<std::net::IpAddr>,
    usb_session_id: Option<u64>,
    state: &ServerState,
    ipc: &IpcBridge,
    last_seq_seen: &mut Option<u32>,
) {
    if buf.len() < 5 || buf[0..4] != phonevr_proto::MAGIC {
        return;
    }
    let Ok(ptype) = PacketType::try_from(buf[4]) else {
        return;
    };

    match ptype {
        PacketType::ImuPose | PacketType::Pose6Dof => {
            if let Ok(pose) = ImuPosePacket::decode(buf) {
                if let Some(prev) = *last_seq_seen {
                    let diff = pose.seq.wrapping_sub(prev);
                    if diff == 0 || (diff > 0x8000_0000 && prev.wrapping_sub(pose.seq) < 1000) {
                        return;
                    }
                }
                *last_seq_seen = Some(pose.seq);

                // For 3DoF ImuPose, keep position at [0,0,0]; for 6DoF Pose6Dof, linear_accel carries [px, py, pz]
                let pos = if ptype == PacketType::Pose6Dof {
                    pose.linear_accel
                } else {
                    [0.0, 0.0, 0.0]
                };
                ipc.update_pose(
                    pose.seq as u64,
                    pose.timestamp_ns,
                    pose.quat,
                    pose.angular_vel,
                    pos,
                );
                state.latest_pose_seq.store(pose.seq, Ordering::Release);
                state.imu_packets_rx.fetch_add(1, Ordering::Relaxed);

                let mut tr_guard = state.client_transport.lock().unwrap();
                if tr_guard.is_none() {
                    let new_tr = if let Some(sid) = usb_session_id {
                        println!("Phone auto-connected via USB (usbmuxd session #{sid})");
                        Some(VideoTransport::UsbTcp(sid))
                    } else {
                        src_ip.map(|ip| {
                            let addr = SocketAddr::new(ip, DEFAULT_VIDEO_PORT);
                            println!("Phone auto-connected via IMU: {addr}");
                            VideoTransport::Udp(addr)
                        })
                    };
                    if let Some(tr) = new_tr {
                        let cfg = *state.client_config.lock().unwrap();
                        ipc.update_client_config(
                            cfg.width as u32,
                            cfg.height as u32,
                            cfg.refresh_hz as f32,
                            cfg.ipd_mm / 1000.0,
                            true,
                        );
                        *tr_guard = Some(tr);
                    }
                }
            }
        }
        PacketType::ClientConfig => {
            if let Ok(cfg) = ClientConfigPacket::decode(buf) {
                if cfg.width >= 64 && cfg.height >= 64 && cfg.refresh_hz >= 30 && cfg.video_port > 0 {
                    let new_tr = if let Some(sid) = usb_session_id {
                        VideoTransport::UsbTcp(sid)
                    } else if let Some(ip) = src_ip {
                        VideoTransport::Udp(SocketAddr::new(ip, cfg.video_port))
                    } else {
                        return;
                    };

                    let min_br = 2_000.min(state.max_cli_bitrate_kbps);
                    let effective_bitrate = cfg
                        .target_bitrate_kbps
                        .clamp(min_br, state.max_cli_bitrate_kbps);

                    let mut prev_tr = state.client_transport.lock().unwrap();
                    let mut prev_cfg = state.client_config.lock().unwrap();
                    let changed = prev_tr.as_ref() != Some(&new_tr)
                        || prev_cfg.width != cfg.width
                        || prev_cfg.height != cfg.height
                        || prev_cfg.refresh_hz != cfg.refresh_hz
                        || prev_cfg.codec != cfg.codec;

                    if changed {
                        *last_seq_seen = None;
                        println!(
                            "Phone connected ({}): {}x{} @ {}Hz | IPD {:.1}mm | {:?} | {} kbps",
                            if usb_session_id.is_some() { "USB" } else { "UDP" },
                            cfg.width, cfg.height, cfg.refresh_hz, cfg.ipd_mm, cfg.codec, effective_bitrate
                        );
                        ipc.update_client_config(
                            cfg.width as u32,
                            cfg.height as u32,
                            cfg.refresh_hz as f32,
                            cfg.ipd_mm / 1000.0,
                            true,
                        );
                        *prev_cfg = cfg;
                        state
                            .target_bitrate_kbps
                            .store(effective_bitrate, Ordering::Release);
                        *prev_tr = Some(new_tr);
                        state.config_dirty.store(true, Ordering::Release);
                    }
                }
            }
        }
        PacketType::TimingFeedback => {
            if let Ok(fb) = TimingFeedbackPacket::decode(buf) {
                if fb.dropped_frames > 0 || fb.queue_depth > 2 {
                    let cur = state.target_bitrate_kbps.load(Ordering::Acquire);
                    let next = (cur.saturating_mul(9) / 10).max(10_000);
                    state.target_bitrate_kbps.store(next, Ordering::Release);
                }
            }
        }
        PacketType::RequestIdr => {
            state.idr_requested.store(true, Ordering::Release);
        }
        _ => {}
    }
}

fn main() {
    #[cfg(windows)]
    unsafe {
        timeBeginPeriod(1);
    }

    let args: Vec<String> = std::env::args().collect();
    let mut prefer_hevc = true;
    let mut bitrate_kbps: u32 = 25_000;
    let mut control_port: u16 = DEFAULT_CONTROL_PORT;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--h264" => prefer_hevc = false,
            "--hevc" => prefer_hevc = true,
            "--bitrate" if i + 1 < args.len() => {
                bitrate_kbps = args[i + 1].parse().unwrap_or(25_000).clamp(2_000, 150_000);
                i += 1;
            }
            "--port" if i + 1 < args.len() => {
                control_port = args[i + 1].parse().unwrap_or(DEFAULT_CONTROL_PORT);
                i += 1;
            }
            "--help" | "-h" => {
                println!("PhoneVR PC Streamer (UDP + Apple USB usbmuxd)");
                println!("Usage: phonevr-server [--hevc|--h264] [--bitrate KBPS] [--port PORT]");
                return;
            }
            _ => {}
        }
        i += 1;
    }

    println!("PhoneVR Server starting on UDP {control_port} + USB usbmuxd (max bitrate {bitrate_kbps} kbps)...");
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
        client_transport: Mutex::new(None),
        usb_tx: Mutex::new(None),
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

    // Thread 1: UDP IMU & control receiver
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
            handle_incoming_packet(&buf[..len], Some(src.ip()), None, &rx_state, &rx_ipc, &mut last_seq_seen);
        }
    });

    // Thread 2: Apple usbmuxd USB watcher & TCP IMU receiver
    let usb_state = Arc::clone(&state);
    let usb_ipc = Arc::clone(&ipc);
    let usb_running = Arc::clone(&running);
    std::thread::spawn(move || {
        let mut session_id = 1u64;
        while usb_running.load(Ordering::Acquire) {
            let Some(mut stream) = usbmux::connect_iphone_usb() else {
                std::thread::sleep(Duration::from_millis(800));
                continue;
            };

            let sid = session_id;
            session_id += 1;
            let Ok(tx_clone) = stream.try_clone() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            *usb_state.usb_tx.lock().unwrap() = Some(tx_clone);
            *usb_state.client_transport.lock().unwrap() = Some(VideoTransport::UsbTcp(sid));
            usb_state.config_dirty.store(true, Ordering::Release);
            println!("USB tunnel established via usbmuxd (session #{sid})");

            let mut last_seq_seen: Option<u32> = None;
            let mut len_buf = [0u8; 4];
            while usb_running.load(Ordering::Acquire) {
                match stream.read_exact(&mut len_buf) {
                    Ok(()) => {
                        let pkt_len = u32::from_le_bytes(len_buf) as usize;
                        if pkt_len == 0 || pkt_len > 4096 {
                            break;
                        }
                        let mut payload = vec![0u8; pkt_len];
                        if stream.read_exact(&mut payload).is_err() {
                            break;
                        }
                        handle_incoming_packet(&payload, None, Some(sid), &usb_state, &usb_ipc, &mut last_seq_seen);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut || e.kind() == std::io::ErrorKind::WouldBlock => {
                        continue;
                    }
                    Err(_) => break,
                }
            }

            println!("USB tunnel closed (session #{sid})");
            *usb_state.usb_tx.lock().unwrap() = None;
            let mut tr = usb_state.client_transport.lock().unwrap();
            if *tr == Some(VideoTransport::UsbTcp(sid)) {
                *tr = None;
                usb_state.config_dirty.store(true, Ordering::Release);
            }
        }
    });

    // Thread 3: Telemetry monitor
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
            let tr = stat_state.client_transport.lock().unwrap().clone();
            if let Some(t) = tr {
                let mode = match t {
                    VideoTransport::Udp(_) => "UDP",
                    VideoTransport::UsbTcp(_) => "USB",
                };
                println!(
                    "[Stats:{mode}] IMU: {imu_hz} Hz | Video: {vid_fps} fps | Bitrate: {} Mbps",
                    stat_state.target_bitrate_kbps.load(Ordering::Relaxed) / 1000
                );
            }
        }
    });

    let video_sock = UdpSocket::bind("0.0.0.0:0").expect("Failed to bind video sender socket");
    let mut frame_id = 1u32;

    while running.load(Ordering::Acquire) {
        let target_tr = state.client_transport.lock().unwrap().clone();
        let Some(transport) = target_tr else {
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
                    let current_tr = state.client_transport.lock().unwrap().clone();
                    let Some(active_tr) = current_tr else { break };
                    if active_tr != transport {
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
                    match active_tr {
                        VideoTransport::Udp(dst) => {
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
                        }
                        VideoTransport::UsbTcp(sid) => {
                            // Send single length-prefixed frame [u32 len][29B VideoChunkHeader][AU]
                            let hdr = VideoChunkHeader {
                                frame_id,
                                chunk_idx: 0,
                                total_chunks: 1,
                                flags,
                                pose_seq,
                                timestamp_ns: ts_ns,
                                payload_len: au.len().min(u16::MAX as usize) as u16,
                            };
                            let mut hdr_buf = [0u8; VIDEO_CHUNK_HEADER_SIZE];
                            if hdr.encode(&mut hdr_buf).is_ok() {
                                let total_pkt_len = (VIDEO_CHUNK_HEADER_SIZE + au.len()) as u32;
                                let mut usb_guard = state.usb_tx.lock().unwrap();
                                if let Some(ref mut s) = *usb_guard {
                                    let ok = s.write_all(&total_pkt_len.to_le_bytes()).is_ok()
                                        && s.write_all(&hdr_buf).is_ok()
                                        && s.write_all(&au).is_ok()
                                        && s.flush().is_ok();
                                    if !ok {
                                        *usb_guard = None;
                                        let mut tr = state.client_transport.lock().unwrap();
                                        if *tr == Some(VideoTransport::UsbTcp(sid)) {
                                            *tr = None;
                                        }
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                        }
                    }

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
