//! Windows printer-class transport for a green-LED Telink EVK.
//!
//! Official BDT 5.9.6 talks to this mode through `usbprint`, not WinUSB.
//! Host access is `GUID_DEVINTERFACE_USBPRINT` plus the vendor SET/GET IOCTLs.
//! EVK registers use the 16-bit request. DUT memory goes through the EVK
//! swire port at `0xb0`, with 2, 3, or 4 address bytes selected by chip type.

#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::{Duration, Instant};

use crate::error::{msg, Result};
use crate::protocol;
use crate::transport::MemAccess;

#[cfg(windows)]
const SWIRE_PORT: u16 = 0x00b0;
#[cfg(windows)]
const SWIRE_CLOCK: u8 = 0x05;
/// EVK SRAM word that holds the command-mailbox pointer. Official BDT reads it
/// as `0x808014` with chip type `0x12`; the v1 printer request keeps the low 16 bits.
#[cfg(windows)]
const MAILBOX_PTR: u16 = 0x8014;
const ACTIVATE_CMD: u16 = 0x0106;
#[cfg(windows)]
const ACTIVATE_TIMEOUT_MS: u64 = 0x1f40;

pub struct PrinterBus {
    #[cfg(windows)]
    inner: win::Handle,
    verbose: bool,
    log: Vec<String>,
}

impl PrinterBus {
    pub fn open_path(path: &str, verbose: bool) -> Result<Self> {
        #[cfg(windows)]
        {
            let mut bus = Self {
                inner: win::Handle::open(path)?,
                verbose,
                log: Vec::new(),
            };
            bus.swire_sync()?;
            Ok(bus)
        }
        #[cfg(not(windows))]
        {
            let _ = (path, verbose);
            Err(msg("打印机模式只在 Windows 上可用。"))
        }
    }

    #[cfg(windows)]
    fn evk_read(&mut self, addr: u16, len: usize) -> Result<Vec<u8>> {
        let data = self.inner.vendor_get(addr, len)?;
        if self.verbose {
            self.log
                .push(format!("EVK RD {addr:04x}  {}", hex_line(&data)));
        }
        if data.len() != len {
            return Err(msg(format!(
                "EVK 读 0x{addr:04x} 只返回了 {} / {len} 字节",
                data.len()
            )));
        }
        Ok(data)
    }

    #[cfg(windows)]
    fn evk_write(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        if self.verbose {
            self.log
                .push(format!("EVK WR {addr:04x}  {}", hex_line(data)));
        }
        self.inner.vendor_set(addr, data)
    }

    #[cfg(windows)]
    fn evk_read_u8(&mut self, addr: u16) -> Result<u8> {
        Ok(self.evk_read(addr, 1)?[0])
    }

    #[cfg(windows)]
    fn evk_write_u8(&mut self, addr: u16, value: u8) -> Result<()> {
        self.evk_write(addr, &[value])
    }

    /// Same bit toggles as `tl_evk_swire_sync` in `tl_usb4.5.dll`.
    #[cfg(windows)]
    fn swire_sync(&mut self) -> Result<()> {
        let v = self.evk_read_u8(0x61)?;
        self.evk_write_u8(0x61, v & 0x7f)?;
        let v = self.evk_read_u8(0x64)?;
        self.evk_write_u8(0x64, v | 0x80)?;
        let v = self.evk_read_u8(0x586)?;
        self.evk_write_u8(0x586, v | 0x80)?;
        let v = self.evk_read_u8(0x582)?;
        self.evk_write_u8(0x582, v & 0x7f)?;
        let v = self.evk_read_u8(0x583)?;
        self.evk_write_u8(0x583, v | 0x80)?;
        for _ in 0..12 {
            let v = self.evk_read_u8(0x583)?;
            self.evk_write_u8(0x583, v & 0x7f)?;
            let v = self.evk_read_u8(0x583)?;
            self.evk_write_u8(0x583, v | 0x80)?;
        }
        let v = self.evk_read_u8(0x582)?;
        self.evk_write_u8(0x582, v | 0x80)?;
        let v = self.evk_read_u8(0x586)?;
        self.evk_write_u8(0x586, v & 0x7f)?;
        Ok(())
    }

    #[cfg(windows)]
    fn swire_begin(&mut self, addr: u32, width: u8, read: bool) -> Result<()> {
        self.evk_write(SWIRE_PORT, &[0xff, SWIRE_CLOCK])?;
        self.evk_write(SWIRE_PORT, &[0x5a, SWIRE_CLOCK])?;
        for shift in (0..width).rev() {
            let byte = ((addr >> (shift * 8)) & 0xff) as u8;
            self.evk_write(SWIRE_PORT, &[byte, 0x01])?;
        }
        let cmd = if read { 0x80 } else { 0x00 };
        self.evk_write(SWIRE_PORT, &[cmd, 0x01])?;
        Ok(())
    }

    #[cfg(windows)]
    fn swire_end(&mut self) -> Result<()> {
        self.evk_write(SWIRE_PORT, &[0xff, SWIRE_CLOCK])
    }

    /// Official `ac`: read the EVK mailbox pointer twice, post command `0x0106`,
    /// kick the mailbox, and wait until the EVK reports the command byte back.
    pub fn activate(&mut self, chip_type: u8) -> Result<()> {
        #[cfg(windows)]
        {
            let first = self.evk_read_u32(MAILBOX_PTR)?;
            let second = self.evk_read_u32(MAILBOX_PTR)?;
            if first == 0 || first == 0xffff_ffff || first != second {
                return Err(msg(format!(
                    "EVK mailbox 指针不稳定: 0x{first:08x} / 0x{second:08x}"
                )));
            }
            let mailbox = first.wrapping_add(4) as u16;
            let packet = activate_packet(chip_type);
            self.evk_write(mailbox, &packet)?;
            self.evk_write(mailbox.wrapping_add(4), &[1])?;
            let deadline = Instant::now() + Duration::from_millis(ACTIVATE_TIMEOUT_MS);
            loop {
                let status = self.evk_read(mailbox, 8)?;
                let word = u32::from_le_bytes(status[..4].try_into().unwrap());
                if word != 0 && status[4] != 1 {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(msg("激活超时。EVK 没有回报命令结果。"));
                }
                thread::sleep(Duration::from_millis(10));
            }
            let done = self.evk_read(mailbox, 8)?;
            if done[5] != (ACTIVATE_CMD as u8) {
                return Err(msg(format!(
                    "激活失败，EVK 回报命令字节 0x{:02x}",
                    done[5]
                )));
            }
            let result = u16::from_le_bytes([done[6], done[7]]);
            let kind = (result >> 9) as u8;
            if kind == 1 || kind == 3 || (result & 0x1ff) > 0x100 {
                return Err(msg(format!("激活失败，EVK 结果 0x{result:04x}")));
            }
            if self.verbose {
                self.log.push(format!(
                    "ACT mailbox {mailbox:04x}  {}",
                    hex_line(&done)
                ));
            }
            self.swire_sync()?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = chip_type;
            Err(msg("打印机模式只在 Windows 上可用。"))
        }
    }

    #[cfg(windows)]
    fn evk_read_u32(&mut self, addr: u16) -> Result<u32> {
        let raw = self.evk_read(addr, 4)?;
        Ok(u32::from_le_bytes(raw.try_into().unwrap()))
    }
}

fn activate_packet(chip_type: u8) -> [u8; 12] {
    let mut packet = [0u8; 12];
    packet[8] = chip_type;
    packet[10] = ACTIVATE_CMD as u8;
    packet[11] = (ACTIVATE_CMD >> 8) as u8;
    packet
}

impl MemAccess for PrinterBus {
    fn write_mem(&mut self, chip_type: u8, addr: u32, data: &[u8]) -> Result<()> {
        #[cfg(windows)]
        {
            let width = protocol::address_width(chip_type);
            self.swire_begin(addr, width, false)?;
            for byte in data {
                self.evk_write(SWIRE_PORT, &[*byte, 0x01])?;
            }
            self.swire_end()?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (chip_type, addr, data);
            Err(msg("打印机模式只在 Windows 上可用。"))
        }
    }

    fn read_mem(&mut self, chip_type: u8, addr: u32, len: usize) -> Result<Vec<u8>> {
        #[cfg(windows)]
        {
            let width = protocol::address_width(chip_type);
            self.swire_begin(addr, width, true)?;
            let mut out = Vec::with_capacity(len);
            for _ in 0..len {
                self.evk_write(SWIRE_PORT + 1, &[0x02])?;
                out.push(self.evk_read_u8(SWIRE_PORT)?);
            }
            self.swire_end()?;
            if self.verbose {
                self.log.push(format!(
                    "SWS RD {addr:08x}  {}",
                    hex_line(&out)
                ));
            }
            Ok(out)
        }
        #[cfg(not(windows))]
        {
            let _ = (chip_type, addr, len);
            Err(msg("打印机模式只在 Windows 上可用。"))
        }
    }

    fn activate(&mut self, chip_type: u8) -> Result<()> {
        PrinterBus::activate(self, chip_type)
    }

    fn log(&self) -> &[String] {
        &self.log
    }
}

pub fn printer_paths() -> Result<Vec<String>> {
    #[cfg(windows)]
    {
        win::list_paths()
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

pub fn path_matches(path: &str, vendor_id: u16, product_id: u16) -> bool {
    let needle = format!("vid_{vendor_id:04x}&pid_{product_id:04x}");
    path.to_ascii_lowercase().contains(&needle)
}

fn hex_line(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(32)
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;

    const DIGCF_PRESENT: u32 = 0x0000_0002;
    const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE_VALUE: isize = -1;
    const IOCTL_USBPRINT_VENDOR_SET_COMMAND: u32 = 0x0022_0038;
    const IOCTL_USBPRINT_VENDOR_GET_COMMAND: u32 = 0x0022_003c;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const GUID_DEVINTERFACE_USBPRINT: Guid = Guid {
        data1: 0x28d7_8fad,
        data2: 0x5a12,
        data3: 0x11d1,
        data4: [0xae, 0x5b, 0x00, 0x00, 0xf8, 0x03, 0xa8, 0xc2],
    };

    #[repr(C)]
    struct SpDeviceInterfaceData {
        cb_size: u32,
        interface_class_guid: Guid,
        flags: u32,
        reserved: usize,
    }

    #[link(name = "setupapi")]
    extern "system" {
        fn SetupDiGetClassDevsW(
            class_guid: *const Guid,
            enumerator: *const u16,
            hwnd: *mut c_void,
            flags: u32,
        ) -> isize;
        fn SetupDiEnumDeviceInterfaces(
            devs: isize,
            dev_info: *mut c_void,
            interface_class_guid: *const Guid,
            member_index: u32,
            interface_data: *mut SpDeviceInterfaceData,
        ) -> i32;
        fn SetupDiGetDeviceInterfaceDetailW(
            devs: isize,
            interface_data: *mut SpDeviceInterfaceData,
            detail: *mut u8,
            detail_size: u32,
            required: *mut u32,
            dev_info: *mut c_void,
        ) -> i32;
        fn SetupDiDestroyDeviceInfoList(devs: isize) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disposition: u32,
            flags: u32,
            template: *mut c_void,
        ) -> isize;
        fn DeviceIoControl(
            handle: isize,
            code: u32,
            in_buf: *const u8,
            in_len: u32,
            out_buf: *mut u8,
            out_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetLastError() -> u32;
    }

    pub struct Handle {
        raw: isize,
    }

    impl Handle {
        pub fn open(path: &str) -> Result<Self> {
            let wide = wide(path);
            let raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    0,
                    ptr::null_mut(),
                )
            };
            if raw == INVALID_HANDLE_VALUE || raw == 0 {
                return Err(msg(format!(
                    "打开打印机 EVK 失败，Win32 错误 {}。路径 {path}",
                    unsafe { GetLastError() }
                )));
            }
            Ok(Self { raw })
        }

        pub fn vendor_set(&self, addr: u16, payload: &[u8]) -> Result<()> {
            if payload.is_empty() {
                return Err(msg("打印机写操作没有数据"));
            }
            let packet = vendor_packet(addr, payload);
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    self.raw,
                    IOCTL_USBPRINT_VENDOR_SET_COMMAND,
                    packet.as_ptr(),
                    packet.len() as u32,
                    ptr::null_mut(),
                    0,
                    &mut returned,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(msg(format!(
                    "打印机写 0x{addr:04x} 失败，Win32 错误 {}",
                    unsafe { GetLastError() }
                )));
            }
            Ok(())
        }

        pub fn vendor_get(&self, addr: u16, len: usize) -> Result<Vec<u8>> {
            let mut input = [0u8; 16];
            input[0] = 0x02;
            input[1] = (addr >> 8) as u8;
            input[2] = addr as u8;
            let mut output = vec![0u8; len + 8];
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    self.raw,
                    IOCTL_USBPRINT_VENDOR_GET_COMMAND,
                    input.as_ptr(),
                    input.len() as u32,
                    output.as_mut_ptr(),
                    output.len() as u32,
                    &mut returned,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(msg(format!(
                    "打印机读 0x{addr:04x} 失败，Win32 错误 {}",
                    unsafe { GetLastError() }
                )));
            }
            output.truncate(returned as usize);
            Ok(output)
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.raw);
            }
        }
    }

    pub fn list_paths() -> Result<Vec<String>> {
        let devs = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_USBPRINT,
                ptr::null(),
                ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if devs == INVALID_HANDLE_VALUE {
            return Err(msg(format!(
                "列举打印机接口失败，Win32 错误 {}",
                unsafe { GetLastError() }
            )));
        }
        let mut paths = Vec::new();
        let mut index = 0u32;
        loop {
            let mut iface = SpDeviceInterfaceData {
                cb_size: std::mem::size_of::<SpDeviceInterfaceData>() as u32,
                interface_class_guid: Guid {
                    data1: 0,
                    data2: 0,
                    data3: 0,
                    data4: [0; 8],
                },
                flags: 0,
                reserved: 0,
            };
            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(
                    devs,
                    ptr::null_mut(),
                    &GUID_DEVINTERFACE_USBPRINT,
                    index,
                    &mut iface,
                )
            };
            if ok == 0 {
                break;
            }
            if let Some(path) = interface_path(devs, &mut iface) {
                let lower = path.to_ascii_lowercase();
                if lower.contains("vid_248a&pid_") && known_pid(&lower) {
                    paths.push(path);
                }
            }
            index += 1;
        }
        unsafe {
            SetupDiDestroyDeviceInfoList(devs);
        }
        Ok(paths)
    }

    fn interface_path(devs: isize, iface: &mut SpDeviceInterfaceData) -> Option<String> {
        let mut needed = 0u32;
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                devs,
                iface,
                ptr::null_mut(),
                0,
                &mut needed,
                ptr::null_mut(),
            );
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let cb = if cfg!(target_pointer_width = "64") {
            8
        } else {
            6
        };
        buf[..4].copy_from_slice(&(cb as u32).to_le_bytes());
        let ok = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                devs,
                iface,
                buf.as_mut_ptr(),
                needed,
                &mut needed,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let wide = unsafe {
            std::slice::from_raw_parts(buf.as_ptr().add(4) as *const u16, (buf.len() - 4) / 2)
        };
        let end = wide.iter().position(|c| *c == 0).unwrap_or(wide.len());
        Some(String::from_utf16_lossy(&wide[..end]))
    }

    fn known_pid(path: &str) -> bool {
        crate::protocol::PIDS.iter().any(|pid| {
            path.contains(&format!("pid_{pid:04x}"))
        })
    }

    fn vendor_packet(addr: u16, payload: &[u8]) -> Vec<u8> {
        let mut packet = vec![0u8; 8 + payload.len()];
        packet[0] = 0x02;
        packet[1] = (addr >> 8) as u8;
        packet[2] = addr as u8;
        for slot in &mut packet[3..8] {
            *slot = payload[0];
        }
        packet[8..].copy_from_slice(payload);
        packet
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::vendor_packet;

        #[test]
        fn vendor_write_uses_the_official_eight_byte_header() {
            let packet = vendor_packet(0x00b0, &[0x5a, 0x05]);
            assert_eq!(
                packet,
                vec![0x02, 0x00, 0xb0, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0x5a, 0x05]
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::activate_packet;

    #[test]
    fn activate_packet_matches_official_mailbox_header() {
        assert_eq!(
            activate_packet(0x22),
            [0, 0, 0, 0, 0, 0, 0, 0, 0x22, 0, 0x06, 0x01]
        );
    }
}
