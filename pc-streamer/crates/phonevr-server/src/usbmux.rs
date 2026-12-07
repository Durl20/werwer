//! Apple usbmuxd (127.0.0.1:27015) USB tunnel client for iPhone without Personal Hotspot.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub const USBMUXD_ADDR: &str = "127.0.0.1:27015";
pub const IPHONE_USB_PORT: u16 = 9945;

fn send_plist(stream: &mut TcpStream, tag: u32, xml: &str) -> std::io::Result<()> {
    let body = xml.as_bytes();
    let total_len = (16 + body.len()) as u32;
    let mut hdr = [0u8; 16];
    hdr[0..4].copy_from_slice(&total_len.to_le_bytes());
    hdr[4..8].copy_from_slice(&1u32.to_le_bytes()); // version 1
    hdr[8..12].copy_from_slice(&8u32.to_le_bytes()); // message = plist (8)
    hdr[12..16].copy_from_slice(&tag.to_le_bytes());
    stream.write_all(&hdr)?;
    stream.write_all(body)?;
    stream.flush()
}

fn recv_plist(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut hdr = [0u8; 16];
    stream.read_exact(&mut hdr)?;
    let total_len = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
    if total_len < 16 || total_len > 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid usbmuxd packet length",
        ));
    }
    let mut body = vec![0u8; total_len - 16];
    stream.read_exact(&mut body)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn find_usb_device_id(xml: &str) -> Option<u32> {
    // Each device entry is a <dict> inside DeviceList; look for ConnectionType = USB and DeviceID
    for block in xml.split("<dict>").skip(2) {
        if !block.contains("<string>USB</string>") {
            continue;
        }
        if let Some(pos) = block.find("<key>DeviceID</key>") {
            let rest = &block[pos..];
            if let Some(int_start) = rest.find("<integer>") {
                let after = &rest[int_start + 9..];
                if let Some(int_end) = after.find("</integer>") {
                    if let Ok(id) = after[..int_end].trim().parse::<u32>() {
                        return Some(id);
                    }
                }
            }
        }
    }
    None
}

fn parse_result_number(xml: &str) -> Option<i32> {
    let pos = xml.find("<key>Number</key>")?;
    let rest = &xml[pos..];
    let int_start = rest.find("<integer>")?;
    let after = &rest[int_start + 9..];
    let int_end = after.find("</integer>")?;
    after[..int_end].trim().parse::<i32>().ok()
}

/// Attempts to open a direct TCP tunnel over USB to iPhone port `IPHONE_USB_PORT` (9945).
pub fn connect_iphone_usb() -> Option<TcpStream> {
    let mut list_sock = TcpStream::connect_timeout(
        &USBMUXD_ADDR.parse().ok()?,
        Duration::from_millis(500),
    )
    .ok()?;
    list_sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
    list_sock.set_write_timeout(Some(Duration::from_secs(2))).ok();

    let list_xml = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">",
        "<plist version=\"1.0\"><dict>",
        "<key>MessageType</key><string>ListDevices</string>",
        "<key>ClientVersionString</key><string>PhoneVR</string>",
        "<key>ProgName</key><string>phonevr-server</string>",
        "</dict></plist>"
    );
    send_plist(&mut list_sock, 1, list_xml).ok()?;
    let resp = recv_plist(&mut list_sock).ok()?;
    let device_id = find_usb_device_id(&resp)?;

    let mut tunnel = TcpStream::connect_timeout(
        &USBMUXD_ADDR.parse().ok()?,
        Duration::from_millis(500),
    )
    .ok()?;
    tunnel.set_read_timeout(Some(Duration::from_secs(2))).ok();
    tunnel.set_write_timeout(Some(Duration::from_secs(2))).ok();

    // usbmuxd expects PortNumber in network byte order (htons)
    let port_be = IPHONE_USB_PORT.swap_bytes();
    let connect_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict><key>MessageType</key><string>Connect</string><key>ClientVersionString</key><string>PhoneVR</string><key>ProgName</key><string>phonevr-server</string><key>DeviceID</key><integer>{device_id}</integer><key>PortNumber</key><integer>{port_be}</integer></dict></plist>"
    );
    send_plist(&mut tunnel, 2, &connect_xml).ok()?;
    let conn_resp = recv_plist(&mut tunnel).ok()?;
    if parse_result_number(&conn_resp) != Some(0) {
        return None;
    }

    tunnel.set_nodelay(true).ok();
    tunnel.set_read_timeout(Some(Duration::from_secs(5))).ok();
    tunnel.set_write_timeout(Some(Duration::from_secs(2))).ok();
    Some(tunnel)
}
