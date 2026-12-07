//! Low-latency Annex-B Access-Unit splitter and hardware encoder launcher (NVENC / AMF / QSV / x264).

use std::io::{BufReader, Read};
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareEncoder {
    HevcNvenc,
    H264Nvenc,
    HevcAmf,
    H264Amf,
    HevcQsv,
    H264Qsv,
    Libx264ZeroLatency,
}

impl HardwareEncoder {
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::HevcNvenc => "hevc_nvenc",
            Self::H264Nvenc => "h264_nvenc",
            Self::HevcAmf => "hevc_amf",
            Self::H264Amf => "h264_amf",
            Self::HevcQsv => "hevc_qsv",
            Self::H264Qsv => "h264_qsv",
            Self::Libx264ZeroLatency => "libx264",
        }
    }

    pub fn is_hevc(self) -> bool {
        matches!(self, Self::HevcNvenc | Self::HevcAmf | Self::HevcQsv)
    }
}

/// Probes `ffmpeg` for available low-latency hardware encoders in priority order.
pub fn detect_best_encoder(prefer_hevc: bool) -> Option<HardwareEncoder> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);

    let candidates: &[HardwareEncoder] = if prefer_hevc {
        &[
            HardwareEncoder::HevcNvenc,
            HardwareEncoder::HevcAmf,
            HardwareEncoder::HevcQsv,
            HardwareEncoder::H264Nvenc,
            HardwareEncoder::H264Amf,
            HardwareEncoder::H264Qsv,
            HardwareEncoder::Libx264ZeroLatency,
        ]
    } else {
        &[
            HardwareEncoder::H264Nvenc,
            HardwareEncoder::H264Amf,
            HardwareEncoder::H264Qsv,
            HardwareEncoder::Libx264ZeroLatency,
        ]
    };

    candidates
        .iter()
        .copied()
        .find(|enc| text.contains(enc.ffmpeg_name()))
}

pub struct CapturePipeline {
    pub capture: Option<Child>,
    pub encoder: Child,
}

impl CapturePipeline {
    pub fn kill(&mut self) {
        let _ = self.encoder.kill();
        let _ = self.encoder.wait();
        if let Some(mut cap) = self.capture.take() {
            let _ = cap.kill();
            let _ = cap.wait();
        }
    }
}

impl Drop for CapturePipeline {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spawns `phonevr-capture.exe` (direct SteamVR D3D11 SharedTexture -> NV12) piped into `ffmpeg`.
pub fn spawn_steamvr_encoder(
    encoder: HardwareEncoder,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
) -> Result<CapturePipeline, String> {
    let even_w = (width.max(64)) & !1;
    let even_h = (height.max(64)) & !1;
    let safe_fps = fps.max(30);
    let safe_bitrate = bitrate_kbps.max(2_000);

    let bitrate = format!("{safe_bitrate}k");
    let maxrate = format!("{safe_bitrate}k");
    let bufsize = format!("{}k", (safe_bitrate / safe_fps).max(200));
    let fps_str = safe_fps.to_string();
    let gop_str = safe_fps.to_string(); // 1-second GOP
    let size_str = format!("{even_w}x{even_h}");

    let capture_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("phonevr-capture.exe")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| std::path::PathBuf::from("phonevr-capture.exe"));

    let mut cap_child = Command::new(&capture_exe)
        .args([even_w.to_string(), even_h.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("Failed to spawn {}: {e}", capture_exe.display()))?;

    let cap_stdout = match cap_child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = cap_child.kill();
            let _ = cap_child.wait();
            return Err("Missing capture stdout".into());
        }
    };

    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-fflags".to_string(),
        "nobuffer".to_string(),
        "-probesize".to_string(),
        "32".to_string(),
        "-analyzeduration".to_string(),
        "0".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "nv12".to_string(),
        "-s".to_string(),
        size_str,
        "-framerate".to_string(),
        fps_str.clone(),
        "-i".to_string(),
        "pipe:0".to_string(),
        "-c:v".to_string(),
        encoder.ffmpeg_name().to_string(),
        "-b:v".to_string(),
        bitrate,
        "-maxrate".to_string(),
        maxrate,
        "-bufsize".to_string(),
        bufsize,
        "-g".to_string(),
        gop_str,
    ];

    match encoder {
        HardwareEncoder::HevcNvenc | HardwareEncoder::H264Nvenc => {
            args.extend([
                "-preset".into(),
                "p1".into(),
                "-tune".into(),
                "ull".into(),
                "-zerolatency".into(),
                "1".into(),
                "-rc".into(),
                "cbr".into(),
                "-bf".into(),
                "0".into(),
                "-forced-idr".into(),
                "1".into(),
            ]);
            if matches!(encoder, HardwareEncoder::HevcNvenc) {
                args.extend(["-split_encode_mode".into(), "disabled".into()]);
            }
        }
        HardwareEncoder::HevcAmf | HardwareEncoder::H264Amf => {
            args.extend([
                "-usage".into(),
                "ultralowlatency".into(),
                "-rc".into(),
                "cbr".into(),
                "-header_insertion_mode".into(),
                "idr".into(),
                "-bf".into(),
                "0".into(),
            ]);
        }
        HardwareEncoder::HevcQsv | HardwareEncoder::H264Qsv => {
            args.extend([
                "-preset".into(),
                "veryfast".into(),
                "-async_depth".into(),
                "1".into(),
                "-bf".into(),
                "0".into(),
            ]);
            if matches!(encoder, HardwareEncoder::H264Qsv) {
                args.extend(["-look_ahead".into(), "0".into()]);
            }
        }
        HardwareEncoder::Libx264ZeroLatency => {
            args.extend([
                "-preset".into(),
                "ultrafast".into(),
                "-tune".into(),
                "zerolatency".into(),
                "-x264-params".into(),
                "slices=1:repeat-headers=1".into(),
                "-bf".into(),
                "0".into(),
            ]);
        }
    }

    let format_out = if encoder.is_hevc() { "hevc" } else { "h264" };
    args.extend([
        "-flush_packets".into(),
        "1".into(),
        "-f".into(),
        format_out.into(),
        "pipe:1".into(),
    ]);

    let enc_child = match Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::from(cap_stdout))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = cap_child.kill();
            let _ = cap_child.wait();
            return Err(format!("Failed to spawn ffmpeg: {e}"));
        }
    };

    Ok(CapturePipeline {
        capture: Some(cap_child),
        encoder: enc_child,
    })
}

/// Groups Annex-B NAL units into complete Access Units (e.g. VPS+SPS+PPS+IDR in one packet),
/// emitting each AU immediately when the next AU starts.
pub struct AnnexBAuSplitter {
    buf: Vec<u8>,
    scan_pos: usize,
    au_start: Option<usize>,
    has_vcl_in_au: bool,
    is_hevc: bool,
}

impl AnnexBAuSplitter {
    pub fn new(is_hevc: bool) -> Self {
        Self {
            buf: Vec::with_capacity(512 * 1024),
            scan_pos: 0,
            au_start: None,
            has_vcl_in_au: false,
            is_hevc,
        }
    }

    pub fn read_next_au<R: Read>(
        &mut self,
        reader: &mut BufReader<R>,
    ) -> std::io::Result<Option<Vec<u8>>> {
        let mut tmp = [0u8; 65536];
        loop {
            if let Some(au) = self.try_extract_au() {
                return Ok(Some(au));
            }
            let n = reader.read(&mut tmp)?;
            if n == 0 {
                if let Some(start) = self.au_start.take() {
                    let rem = if self.has_vcl_in_au {
                        self.buf[start..].to_vec()
                    } else {
                        Vec::new()
                    };
                    self.buf.clear();
                    self.scan_pos = 0;
                    self.has_vcl_in_au = false;
                    if !rem.is_empty() {
                        return Ok(Some(rem));
                    }
                }
                return Ok(None);
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn try_extract_au(&mut self) -> Option<Vec<u8>> {
        while let Some((sc_pos, sc_len)) = find_start_code(&self.buf, self.scan_pos) {
            let hdr_pos = sc_pos + sc_len;
            let min_hdr = if self.is_hevc { 3 } else { 2 };
            if hdr_pos + min_hdr > self.buf.len() {
                // Need NAL header + first slice byte
                self.scan_pos = sc_pos;
                return None;
            }
            let nal_hdr = self.buf[hdr_pos];
            let (is_vcl, is_first_slice) = if self.is_hevc {
                let ntype = (nal_hdr >> 1) & 0x3F;
                let vcl = ntype <= 31;
                let first_slice = vcl && (self.buf[hdr_pos + 2] & 0x80) != 0;
                (vcl, first_slice)
            } else {
                let ntype = nal_hdr & 0x1F;
                let vcl = matches!(ntype, 1..=5);
                // In H.264 Exp-Golomb, first_mb_in_slice == 0 starts with bit '1' (0x80)
                let first_slice = vcl && (self.buf[hdr_pos + 1] & 0x80) != 0;
                (vcl, first_slice)
            };

            if self.au_start.is_none() {
                self.au_start = Some(sc_pos);
                self.has_vcl_in_au = is_vcl;
                self.scan_pos = hdr_pos + 1;
                continue;
            }

            // Start a new AU only when we already have a VCL slice and encounter:
            // - a new first slice of a picture, or
            // - a non-VCL header (AUD/VPS/SPS/PPS)
            let starts_new_au = self.has_vcl_in_au && (!is_vcl || is_first_slice);

            if starts_new_au {
                let start = self.au_start.unwrap();
                let au = self.buf[start..sc_pos].to_vec();
                self.buf.drain(..sc_pos);
                self.au_start = Some(0);
                self.has_vcl_in_au = is_vcl;
                self.scan_pos = sc_len + 1;
                return Some(au);
            } else {
                if is_vcl {
                    self.has_vcl_in_au = true;
                }
                self.scan_pos = hdr_pos + 1;
            }
        }
        // Keep last 3 bytes in case a start code spans read boundaries
        self.scan_pos = self.buf.len().saturating_sub(3);
        None
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if data.len() < from + 3 {
        return None;
    }
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn annexb_au_splitter_groups_sps_pps_idr() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, // SPS (non-VCL)
            0, 0, 0, 1, 0x68, 0xCE,       // PPS (non-VCL)
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR (VCL)
            0, 0, 0, 1, 0x41, 0x9A, 0x01, // P-frame (VCL)
        ];
        let mut reader = BufReader::new(Cursor::new(&stream[..]));
        let mut splitter = AnnexBAuSplitter::new(false);
        let au1 = splitter.read_next_au(&mut reader).unwrap().unwrap();
        let au2 = splitter.read_next_au(&mut reader).unwrap().unwrap();
        assert_eq!(au1, stream[..20]);
        assert_eq!(au2, stream[20..]);
        assert!(splitter.read_next_au(&mut reader).unwrap().is_none());
    }
}
