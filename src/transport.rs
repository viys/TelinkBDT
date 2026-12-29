//! Swire memory access over the EVK bulk endpoints.
//!
//! `MemAccess` is the only thing the burner talks to. USB and the in-memory
//! mock both implement it, so the flash sequence can be tested without a chip.

use std::future::Future;
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{msg, Result};
use crate::printer::{self, PrinterBus};
use crate::protocol::{self, Direction, EP_IN, EP_OUT, PIDS, USB_TIMEOUT_MS, VID};

pub trait MemAccess {
    fn write_mem(&mut self, chip_type: u8, addr: u32, data: &[u8]) -> Result<()>;
    fn read_mem(&mut self, chip_type: u8, addr: u32, len: usize) -> Result<Vec<u8>>;
    fn activate(&mut self, _chip_type: u8) -> Result<()> {
        Ok(())
    }
    fn log(&self) -> &[String] {
        &[]
    }
}

/// Remembers every frame and answers the DUT mailbox the way a running loader does.
pub struct MockBus {
    pub mailbox: u32,
    pub writes: Vec<(u32, Vec<u8>)>,
    pub log: Vec<String>,
    last_cmd: u8,
    staging_off: u32,
}

impl MockBus {
    pub fn new(mailbox: u32) -> Self {
        Self {
            mailbox,
            writes: Vec::new(),
            log: Vec::new(),
            last_cmd: 0,
            staging_off: 0x100,
        }
    }
}

impl MemAccess for MockBus {
    fn write_mem(&mut self, _chip_type: u8, addr: u32, data: &[u8]) -> Result<()> {
        if addr == self.mailbox.wrapping_add(7) && data.len() == 1 && data[0] & 0x80 != 0 {
            self.last_cmd = data[0] & 0x7f;
        }
        self.writes.push((addr, data.to_vec()));
        Ok(())
    }

    fn read_mem(&mut self, _chip_type: u8, addr: u32, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        if addr == self.mailbox.wrapping_add(4) && len >= 4 {
            buf[2] = self.last_cmd;
            buf[3] = 0;
            if len >= 12 {
                buf[8..12].copy_from_slice(&self.staging_off.to_le_bytes());
            }
        }
        Ok(buf)
    }

    fn log(&self) -> &[String] {
        &self.log
    }
}

#[derive(Clone, Debug)]
pub struct DeviceId {
    pub vendor_id: u16,
    pub product_id: u16,
    pub bus: u8,
    pub address: u8,
    pub product: String,
    /// Green LED / Windows `usbprint`. Blue LED stays on the WinUSB path.
    pub printer: bool,
    pub printer_path: Option<String>,
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = if self.printer { "打印机" } else { "WinUSB" };
        write!(
            f,
            "vid_{:04x}&pid_{:04x}&bus_{:03}&addr_{:03}  {}  {}",
            self.vendor_id, self.product_id, self.bus, self.address, mode, self.product
        )
    }
}

pub fn list_evks() -> Result<Vec<DeviceId>> {
    let devices = nusb::list_devices().map_err(|err| msg(format!("列举 USB 失败: {err}")))?;
    let printer_paths = printer::printer_paths()?;
    let mut found = Vec::new();
    for info in devices {
        if info.vendor_id() == VID && PIDS.contains(&info.product_id()) {
            let printer_path = printer_paths
                .iter()
                .find(|path| printer::path_matches(path, info.vendor_id(), info.product_id()));
            found.push(DeviceId {
                vendor_id: info.vendor_id(),
                product_id: info.product_id(),
                bus: info.bus_number(),
                address: info.device_address(),
                product: info.product_string().unwrap_or("Telink EVK").to_string(),
                printer: printer_path.is_some(),
                printer_path: printer_path.cloned(),
            });
        }
    }
    Ok(found)
}

pub enum Bus {
    Usb(UsbBus),
    Printer(PrinterBus),
}

impl Bus {
    pub fn open(index: Option<usize>, verbose: bool) -> Result<Self> {
        let devices = list_evks()?;
        if devices.is_empty() {
            return Err(msg(
                "没有找到 Telink EVK（VID 248A，PID 8266/5320/826A/3228）。\
                 绿色灯走 Windows 打印机驱动，蓝色灯走 WinUSB。",
            ));
        }
        if devices.len() > 1 && index.is_none() {
            let lines: Vec<_> = devices
                .iter()
                .enumerate()
                .map(|(i, id)| format!("  [{i}] {id}"))
                .collect();
            return Err(msg(format!(
                "插着 {} 个 EVK，请加 --index N 选择其中一个:\n{}",
                devices.len(),
                lines.join("\n")
            )));
        }
        let pick = index.unwrap_or(0);
        let info = devices
            .get(pick)
            .ok_or_else(|| msg(format!("--index {pick} 超出已连接的 EVK 数量")))?;
        if info.printer {
            let path = info
                .printer_path
                .as_deref()
                .ok_or_else(|| msg("打印机模式 EVK 没有设备路径"))?;
            Ok(Self::Printer(PrinterBus::open_path(path, verbose)?))
        } else {
            Ok(Self::Usb(UsbBus::open(Some(pick), verbose)?))
        }
    }
}

impl MemAccess for Bus {
    fn write_mem(&mut self, chip_type: u8, addr: u32, data: &[u8]) -> Result<()> {
        match self {
            Self::Usb(bus) => bus.write_mem(chip_type, addr, data),
            Self::Printer(bus) => bus.write_mem(chip_type, addr, data),
        }
    }

    fn read_mem(&mut self, chip_type: u8, addr: u32, len: usize) -> Result<Vec<u8>> {
        match self {
            Self::Usb(bus) => bus.read_mem(chip_type, addr, len),
            Self::Printer(bus) => bus.read_mem(chip_type, addr, len),
        }
    }

    fn activate(&mut self, chip_type: u8) -> Result<()> {
        match self {
            Self::Usb(bus) => bus.activate(chip_type),
            Self::Printer(bus) => bus.activate(chip_type),
        }
    }

    fn log(&self) -> &[String] {
        match self {
            Self::Usb(bus) => bus.log(),
            Self::Printer(bus) => bus.log(),
        }
    }
}

pub struct UsbBus {
    interface: nusb::Interface,
    out_ep: u8,
    in_ep: u8,
    packet: usize,
    verbose: bool,
    log: Vec<String>,
}

impl UsbBus {
    pub fn open(index: Option<usize>, verbose: bool) -> Result<Self> {
        let devices: Vec<_> = nusb::list_devices()
            .map_err(|err| msg(format!("列举 USB 失败: {err}")))?
            .filter(|info| info.vendor_id() == VID && PIDS.contains(&info.product_id()))
            .collect();
        if devices.is_empty() {
            return Err(msg(
                "没有找到 WinUSB 模式的 Telink EVK（VID 248A，PID 8266/5320/826A/3228）。\
                 蓝色灯需要 WinUSB。绿色灯走打印机驱动，由另一条通道打开。",
            ));
        }
        if devices.len() > 1 && index.is_none() {
            let lines: Vec<_> = devices
                .iter()
                .enumerate()
                .map(|(i, info)| {
                    format!(
                        "  [{i}] vid_{:04x}&pid_{:04x}&addr_{:03}",
                        info.vendor_id(),
                        info.product_id(),
                        info.device_address()
                    )
                })
                .collect();
            return Err(msg(format!(
                "插着 {} 个 EVK，请加 --index N 选择其中一个:\n{}",
                devices.len(),
                lines.join("\n")
            )));
        }
        let pick = index.unwrap_or(0);
        let info = devices
            .get(pick)
            .ok_or_else(|| msg(format!("--index {pick} 超出已连接的 EVK 数量")))?;
        let device = info.open().map_err(|err| {
            msg(format!(
                "打开 EVK 失败: {err}。确认 Zadig 里这个设备的驱动是 WinUSB。"
            ))
        })?;
        let (interface, out_ep, in_ep, packet) = claim(&device)?;
        Ok(Self {
            interface,
            out_ep,
            in_ep,
            packet,
            verbose,
            log: Vec::new(),
        })
    }
}

struct EpPair {
    interface: u8,
    out_ep: u8,
    in_ep: u8,
    packet: usize,
    exact: bool,
}

fn claim(device: &nusb::Device) -> Result<(nusb::Interface, u8, u8, usize)> {
    let cfg = device
        .active_configuration()
        .map_err(|err| msg(format!("读 USB 配置失败: {err}")))?;
    let mut pairs = Vec::new();
    for alt in cfg.interface_alt_settings() {
        let mut out_ep = None;
        let mut in_ep = None;
        let mut exact_out = false;
        let mut exact_in = false;
        let mut packet = 64usize;
        for ep in alt.endpoints() {
            if ep.transfer_type() != nusb::transfer::EndpointType::Bulk {
                continue;
            }
            let addr = ep.address();
            if ep.direction() == nusb::transfer::Direction::Out {
                if addr == EP_OUT {
                    out_ep = Some(addr);
                    exact_out = true;
                } else if out_ep.is_none() {
                    out_ep = Some(addr);
                }
            } else if addr == EP_IN {
                in_ep = Some(addr);
                exact_in = true;
                packet = ep.max_packet_size().max(1);
            } else if in_ep.is_none() {
                in_ep = Some(addr);
                packet = ep.max_packet_size().max(1);
            }
        }
        if let (Some(out_ep), Some(in_ep)) = (out_ep, in_ep) {
            pairs.push(EpPair {
                interface: alt.interface_number(),
                out_ep,
                in_ep,
                packet,
                exact: exact_out && exact_in,
            });
        }
    }
    pairs.sort_by_key(|pair| !pair.exact);
    let mut last = String::from("配置里没有成对的 bulk 端点");
    for pair in pairs {
        match device.claim_interface(pair.interface) {
            Ok(interface) => {
                return Ok((interface, pair.out_ep, pair.in_ep, pair.packet));
            }
            Err(err) => {
                last = format!("声明接口 {} 失败: {err}", pair.interface);
            }
        }
    }
    Err(msg(last))
}

impl UsbBus {
    fn exchange(&mut self, out: &[u8], read_len: usize) -> Result<Vec<u8>> {
        let timeout = Duration::from_millis(USB_TIMEOUT_MS);
        if self.verbose {
            self.log
                .push(format!("OUT ep {:02x}  {}", self.out_ep, hex_line(out)));
        }
        let sent = wait_transfer(self.interface.bulk_out(self.out_ep, out.to_vec()), timeout)
            .map_err(|err| msg(format!("USB 发送失败: {err}")))?;
        if sent.actual_length() < out.len() {
            return Err(msg(format!(
                "USB 只发出了 {} / {} 字节",
                sent.actual_length(),
                out.len()
            )));
        }
        if read_len == 0 {
            return Ok(Vec::new());
        }
        let ask = round_up(read_len.max(1), self.packet);
        let data = wait_transfer(
            self.interface
                .bulk_in(self.in_ep, nusb::transfer::RequestBuffer::new(ask)),
            timeout,
        )
        .map_err(|err| msg(format!("USB 接收失败（烧录器没有应答）: {err}")))?;
        if self.verbose {
            self.log
                .push(format!("IN  ep {:02x}  {}", self.in_ep, hex_line(&data)));
        }
        Ok(data)
    }
}

fn round_up(len: usize, packet: usize) -> usize {
    let packet = packet.max(1);
    len.div_ceil(packet) * packet
}

fn wait_transfer<T>(
    fut: impl Future<Output = nusb::transfer::Completion<T>>,
    timeout: Duration,
) -> Result<T> {
    let mut fut = std::pin::pin!(fut);
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(&waker);
    let deadline = Instant::now() + timeout;
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(done) => {
                return done
                    .into_result()
                    .map_err(|err| msg(format!("USB 传输失败: {err}")));
            }
            Poll::Pending => {
                if Instant::now() >= deadline {
                    return Err(msg("USB 传输超时"));
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl MemAccess for UsbBus {
    fn write_mem(&mut self, chip_type: u8, addr: u32, data: &[u8]) -> Result<()> {
        let frame = protocol::frame(chip_type, Direction::Write, addr, data);
        let _ack = self.exchange(&frame, 64)?;
        Ok(())
    }

    fn read_mem(&mut self, chip_type: u8, addr: u32, len: usize) -> Result<Vec<u8>> {
        let count = u32::try_from(len).map_err(|_| msg("读取长度超出 u32"))?;
        let frame = protocol::frame(chip_type, Direction::Read, addr, &[]);
        // The header's count field must be the requested length, not the empty payload.
        let mut frame = frame;
        frame[12..16].copy_from_slice(&count.to_le_bytes());
        let raw = self.exchange(&frame, len.max(64))?;
        Ok(take_payload(&raw, len))
    }

    fn log(&self) -> &[String] {
        &self.log
    }
}

fn take_payload(raw: &[u8], len: usize) -> Vec<u8> {
    let raw = if raw.len() >= 18 && raw[0] == 0xaa && raw[1] == 0xaa {
        &raw[16..]
    } else {
        raw
    };
    let mut out = raw.to_vec();
    out.truncate(len);
    if out.len() < len {
        out.resize(len, 0);
    }
    out
}

fn hex_line(bytes: &[u8]) -> String {
    let shown = bytes.iter().take(32);
    let mut text = shown
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    if bytes.len() > 32 {
        text.push_str(&format!(" … ({} bytes)", bytes.len()));
    }
    text
}
