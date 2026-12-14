//! USB frames used by BDT 5.9.6 `TC.exe` (`usb_transport.c`).
//!
//! Bulk OUT endpoint 0x05, bulk IN endpoint 0x84, timeout 5000 ms.
//! A frame is a 16-byte header, an optional payload, and the trailer `55 55`.
//! If that length is a multiple of 64, one `00` pad byte is appended.

pub const VID: u16 = 0x248A;
/// PIDs `TC.exe` accepts: classic EVK, printer-class, Web Debugger, programmer V5.
pub const PIDS: &[u16] = &[0x8266, 0x5320, 0x826A, 0x3228];
pub const EP_OUT: u8 = 0x05;
pub const EP_IN: u8 = 0x84;
pub const USB_TIMEOUT_MS: u64 = 5_000;

pub const SECTOR: u32 = 0x1000;
pub const PAGE: u32 = 0x100;
pub const PAGE_FAST: u32 = 0x800;

/// Header byte 5. Write transfers use 1, read transfers use 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Write = 1,
    Read = 2,
}

/// Swire address width selected from the chip type, matching `usb_set_header`.
pub fn address_width(chip_type: u8) -> u8 {
    if chip_type <= 0x1f {
        2
    } else if chip_type <= 0x2f {
        3
    } else {
        4
    }
}

/// 16-byte header. `addr` is the target core address. `count` is the byte count.
pub fn header(chip_type: u8, direction: Direction, addr: u32, count: u32) -> [u8; 16] {
    let mut raw = [0u8; 16];
    raw[0] = 0xaa;
    raw[1] = 0xaa;
    raw[2] = chip_type;
    raw[3] = address_width(chip_type);
    raw[4] = chip_type;
    raw[5] = direction as u8;
    raw[6] = 0;
    raw[7] = 0;
    raw[8..12].copy_from_slice(&addr.to_le_bytes());
    raw[12..16].copy_from_slice(&count.to_le_bytes());
    raw
}

pub fn frame(chip_type: u8, direction: Direction, addr: u32, payload: &[u8]) -> Vec<u8> {
    let count = u32::try_from(payload.len()).expect("payload longer than u32");
    let mut out = Vec::with_capacity(16 + payload.len() + 3);
    out.extend_from_slice(&header(chip_type, direction, addr, count));
    out.extend_from_slice(payload);
    out.extend_from_slice(&[0x55, 0x55]);
    if out.len() % 64 == 0 {
        out.push(0);
    }
    out
}

/// Chunk size `TC.exe` picks after reading the DUT mailbox.
/// A hint above 0x200 that is a multiple of 512 selects 2048-byte writes.
pub fn chunk_size(hint: u32) -> u32 {
    if hint > 0x200 && hint & 0x1ff == 0 {
        PAGE_FAST
    } else {
        PAGE
    }
}

pub fn parse_u32(text: &str) -> Option<u32> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    text.parse().ok()
}

/// Official size syntax: `16`, `0x100`, `1k`, `512K`, `1m`.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (number, mult) = if let Some(n) = text.strip_suffix(['k', 'K']) {
        (n, 1024u64)
    } else if let Some(n) = text.strip_suffix(['m', 'M']) {
        (n, 1024 * 1024)
    } else {
        (text, 1)
    };
    let value = if let Some(hex) = number
        .strip_prefix("0x")
        .or_else(|| number.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        number.parse::<u64>().ok()?
    };
    value.checked_mul(mult)
}

pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:04x}  ", i * 16));
        for (n, byte) in chunk.iter().enumerate() {
            if n == 8 {
                out.push(' ');
            }
            out.push_str(&format!("{byte:02x} "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_follows_chip_family() {
        assert_eq!(address_width(0x12), 2);
        assert_eq!(address_width(0x22), 3);
        assert_eq!(address_width(0x35), 4);
    }

    #[test]
    fn write_frame_matches_tc_layout() {
        let frame = frame(0x35, Direction::Write, 0x0004_0100, &[0x11, 0x22]);
        assert_eq!(&frame[..2], &[0xaa, 0xaa]);
        assert_eq!(frame[2], 0x35);
        assert_eq!(frame[3], 4);
        assert_eq!(frame[4], 0x35);
        assert_eq!(frame[5], 1);
        assert_eq!(&frame[8..12], &0x0004_0100u32.to_le_bytes());
        assert_eq!(&frame[12..16], &2u32.to_le_bytes());
        assert_eq!(&frame[16..], &[0x11, 0x22, 0x55, 0x55]);
    }

    #[test]
    fn read_frame_is_header_plus_trailer() {
        let frame = frame(0x22, Direction::Read, 0x80, &[]);
        assert_eq!(frame.len(), 18);
        assert_eq!(frame[3], 3);
        assert_eq!(frame[5], 2);
        assert_eq!(&frame[16..], &[0x55, 0x55]);
    }

    #[test]
    fn pads_when_length_is_a_usb_packet() {
        // 16 header + 46 payload + 2 trailer = 64.
        let frame = frame(0x35, Direction::Write, 0, &[0u8; 46]);
        assert_eq!(frame.len(), 65);
        assert_eq!(*frame.last().unwrap(), 0);
    }

    #[test]
    fn fast_chunk_needs_a_512_aligned_hint() {
        assert_eq!(chunk_size(0), PAGE);
        assert_eq!(chunk_size(0x200), PAGE);
        assert_eq!(chunk_size(0x400), PAGE_FAST);
        assert_eq!(chunk_size(0x500), PAGE);
    }

    #[test]
    fn sizes_accept_official_suffixes() {
        assert_eq!(parse_size("16"), Some(16));
        assert_eq!(parse_size("0x100"), Some(0x100));
        assert_eq!(parse_size("1k"), Some(1024));
        assert_eq!(parse_size("512K"), Some(512 * 1024));
        assert_eq!(parse_size("1m"), Some(1024 * 1024));
        assert_eq!(parse_u32("0x40000"), Some(0x40000));
    }
}
