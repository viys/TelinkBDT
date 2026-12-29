//! DUT mailbox and the flash page-program sequence from `TC.exe`.
//!
//! Only four mailbox opcodes are sent. Each one is the opcode the page-program
//! function actually calls, with the same A/B arguments:
//! `0x40` start, `0x4d` erase a 4KB sector (B = 4), `0x41` program a chunk,
//! `0x50` finish (A = start address, B = total bytes).

use std::thread;
use std::time::Duration;

use crate::chips::{Chip, RegWrite};
use crate::error::{msg, Result};
use crate::protocol::{self, SECTOR};
use crate::transport::MemAccess;

pub const CMD_START: u8 = 0x40;
pub const CMD_PROGRAM: u8 = 0x41;
pub const CMD_ERASE: u8 = 0x4d;
pub const CMD_FINISH: u8 = 0x50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Log(String),
    Progress { done: u64, total: u64 },
}

pub struct Session<T> {
    pub bus: T,
    pub verbose: bool,
}

impl<T: MemAccess> Session<T> {
    pub fn new(bus: T) -> Self {
        Self {
            bus,
            verbose: false,
        }
    }

    pub fn write_bytes(&mut self, chip: &Chip, addr: u32, data: &[u8]) -> Result<()> {
        for (offset, chunk) in data.chunks(256).enumerate() {
            let at = addr.wrapping_add((offset * 256) as u32);
            self.bus.write_mem(chip.type_id, at, chunk)?;
        }
        Ok(())
    }

    pub fn read_bytes(&mut self, chip: &Chip, addr: u32, len: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut left = len;
        let mut at = addr;
        while left > 0 {
            let n = left.min(256);
            let part = self.bus.read_mem(chip.type_id, at, n)?;
            out.extend_from_slice(&part[..n.min(part.len())]);
            at = at.wrapping_add(n as u32);
            left -= n;
        }
        out.truncate(len);
        Ok(out)
    }

    pub fn apply(&mut self, chip: &Chip, write: RegWrite) -> Result<()> {
        self.bus.write_mem(chip.type_id, write.addr, write.bytes)
    }

    /// Mailbox command. `status` is the 16-bit word the DUT returns.
    pub fn dut(&mut self, chip: &Chip, cmd: u8, a: u32, b: u32) -> Result<u16> {
        let base = chip.load_addr;
        self.bus
            .write_mem(chip.type_id, base.wrapping_add(7), &[cmd & 0x7f])?;
        let mut args = [0u8; 8];
        args[..4].copy_from_slice(&a.to_le_bytes());
        args[4..].copy_from_slice(&b.to_le_bytes());
        self.bus
            .write_mem(chip.type_id, base.wrapping_add(8), &args)?;
        self.bus
            .write_mem(chip.type_id, base.wrapping_add(7), &[cmd | 0x80])?;
        for _ in 0..300 {
            let buf = self.bus.read_mem(chip.type_id, base.wrapping_add(4), 12)?;
            if buf.len() < 12 {
                return Err(msg("DUT 状态读回不足 12 字节"));
            }
            if buf[3] & 0x80 == 0 {
                if buf[2] != (cmd & 0x7f) {
                    let again = self.bus.read_mem(chip.type_id, base.wrapping_add(4), 12)?;
                    if again.len() < 12 || again[2] != (cmd & 0x7f) || again[3] & 0x80 != 0 {
                        return Err(msg(format!(
                            "DUT 命令 0x{cmd:02x} 应答的命令字节是 0x{:02x}",
                            buf[2]
                        )));
                    }
                    return status_of(&again);
                }
                return status_of(&buf);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(msg(format!(
            "DUT 命令 0x{cmd:02x} 超时。mailbox 在 0x{base:08x}。\
             确认 DUT 固件已写入并跑起来，且 --mailbox 指向它的加载地址。"
        )))
    }

    pub fn read_product_id(&mut self, chip: &Chip) -> Result<u16> {
        let raw = self.bus.read_mem(chip.type_id, chip.pid_addr, 2)?;
        Ok(u16::from_le_bytes([
            raw.first().copied().unwrap_or(0),
            raw.get(1).copied().unwrap_or(0),
        ]))
    }

    /// Compare the id register with the value BDT expects. Either endian matches.
    pub fn check_link(&mut self, chip: &Chip, force: bool) -> Result<u16> {
        let got = self.read_product_id(chip)?;
        let expect = chip.product_id;
        if expect != 0 && got != expect && got != expect.swap_bytes() {
            let text = format!(
                "芯片 id 是 0x{got:04x}，BDT 里 {name} 的 id 是 0x{expect:04x}。\
                 SWS 口令是 {sws}。接线、芯片型号或 --chip 可能不对。\
                 芯片若在睡眠，先运行 ac。",
                name = chip.name,
                sws = chip.sws
            );
            if !force {
                return Err(msg(text));
            }
        }
        Ok(got)
    }

    pub fn program_flash<F>(
        &mut self,
        chip: &Chip,
        flash_addr: u32,
        image: &[u8],
        force: bool,
        mut on_event: F,
    ) -> Result<()>
    where
        F: FnMut(Event),
    {
        if image.is_empty() {
            return Err(msg("固件是空的"));
        }
        let len = u32::try_from(image.len()).map_err(|_| msg("固件大于 4GB"))?;
        let end = flash_addr
            .checked_add(len)
            .ok_or_else(|| msg("地址加长度溢出"))?;
        if flash_addr % SECTOR != 0 && !force {
            return Err(msg(format!(
                "起始地址 0x{flash_addr:08x} 没有对齐到 4KB。\
                 擦除会清掉整个扇区，确认后加 --force。"
            )));
        }
        let first = flash_addr & !(SECTOR - 1);
        let last = (end - 1) & !(SECTOR - 1);
        let sectors = ((last - first) / SECTOR) + 1;

        on_event(Event::Log(format!(
            "擦除 {sectors} 个扇区，从 0x{first:08x} 起，写入 {len} 字节到 0x{flash_addr:08x}"
        )));

        let status = self.dut(chip, CMD_START, 0, 0)?;
        if status & 0x8000 != 0 {
            return Err(msg(format!("DUT 启动命令 0x40 返回 0x{status:04x}")));
        }
        let info = self
            .bus
            .read_mem(chip.type_id, chip.load_addr.wrapping_add(4), 12)?;
        let hint = u32::from_le_bytes(info[4..8].try_into().unwrap_or([0; 4]));
        let staging_off = u32::from_le_bytes(info[8..12].try_into().unwrap_or([0; 4]));
        let chunk = protocol::chunk_size(hint);
        let staging = if staging_off < 0x20 {
            on_event(Event::Log(format!(
                "DUT 给出的暂存偏移 0x{staging_off:x} 落在 mailbox 上，改用 0x100"
            )));
            chip.load_addr.wrapping_add(0x100)
        } else {
            chip.load_addr.wrapping_add(staging_off)
        };
        on_event(Event::Log(format!(
            "暂存地址 0x{staging:08x}，每块 {chunk} 字节"
        )));

        let mut done = 0usize;
        let mut sector = first;
        while sector <= last {
            self.dut(chip, CMD_ERASE, sector, 4)?;
            if self.verbose {
                on_event(Event::Log(format!("擦除 0x{sector:08x}")));
            }
            let sector_end = sector.saturating_add(SECTOR);
            let write_from = flash_addr.max(sector);
            let write_to = end.min(sector_end);
            let mut cursor = write_from;
            while cursor < write_to {
                let n = ((write_to - cursor) as usize).min(chunk as usize);
                let start = (cursor - flash_addr) as usize;
                self.bus
                    .write_mem(chip.type_id, staging, &image[start..start + n])?;
                self.dut(chip, CMD_PROGRAM, cursor, n as u32)?;
                cursor += n as u32;
                done += n;
                on_event(Event::Progress {
                    done: done as u64,
                    total: len as u64,
                });
            }
            if sector > u32::MAX - SECTOR {
                break;
            }
            sector += SECTOR;
        }
        let fin = self.dut(chip, CMD_FINISH, flash_addr, len)?;
        if fin & 0x8000 != 0 {
            return Err(msg(format!("DUT 结束命令 0x50 返回 0x{fin:04x}")));
        }
        on_event(Event::Log(format!(
            "写入完成，0x{flash_addr:08x} 起 {len} 字节"
        )));
        Ok(())
    }

    /// Sector erase only: `0x40`, one `0x4d` per 4KB (B = 4), then `0x50`.
    pub fn erase_span<F>(
        &mut self,
        chip: &Chip,
        addr: u32,
        len: u32,
        force: bool,
        mut on_event: F,
    ) -> Result<()>
    where
        F: FnMut(Event),
    {
        if len == 0 {
            return Err(msg("擦除长度是 0"));
        }
        let end = addr.checked_add(len).ok_or_else(|| msg("地址加长度溢出"))?;
        if addr % SECTOR != 0 && !force {
            return Err(msg(format!(
                "起始地址 0x{addr:08x} 没有对齐到 4KB。\
                 擦除会清掉整个扇区，确认后加 --force。"
            )));
        }
        let first = addr & !(SECTOR - 1);
        let last = (end - 1) & !(SECTOR - 1);
        self.dut(chip, CMD_START, 0, 0)?;
        let mut sector = first;
        let mut count = 0u32;
        while sector <= last {
            self.dut(chip, CMD_ERASE, sector, 4)?;
            count += 1;
            on_event(Event::Progress {
                done: count as u64,
                total: (((last - first) / SECTOR) + 1) as u64,
            });
            if sector > u32::MAX - SECTOR {
                break;
            }
            sector += SECTOR;
        }
        self.dut(chip, CMD_FINISH, first, end.saturating_sub(first))?;
        on_event(Event::Log(format!(
            "已擦除 {count} 个扇区，从 0x{first:08x} 起"
        )));
        Ok(())
    }
}

fn status_of(buf: &[u8]) -> Result<u16> {
    let status = u16::from_le_bytes([buf[0], buf[1]]);
    if status == 0xffff || status & 0x8000 != 0 {
        return Err(msg(format!("DUT 返回失败状态 0x{status:04x}")));
    }
    Ok(status)
}

pub fn load_dut<T: MemAccess>(
    session: &mut Session<T>,
    chip: &Chip,
    image: &[u8],
    on_event: &mut dyn FnMut(Event),
) -> Result<()> {
    if let Some(stall) = chip.stall {
        session.apply(chip, stall)?;
        on_event(Event::Log(format!("暂停内核 @ 0x{:08x}", stall.addr)));
    }
    on_event(Event::Log(format!(
        "把 DUT 固件 {} 字节写到 0x{:08x}",
        image.len(),
        chip.load_addr
    )));
    session.write_bytes(chip, chip.load_addr, image)?;
    if chip.run.is_empty() {
        on_event(Event::Log(
            "这个型号没有确认过的复位序列，直接对 mailbox 发命令。超时就说明 DUT 没有跑起来。"
                .into(),
        ));
        return Ok(());
    }
    for step in chip.run {
        session.apply(chip, *step)?;
    }
    thread::sleep(Duration::from_millis(50));
    on_event(Event::Log("已按芯片配置启动 DUT".into()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chips::find;
    use crate::transport::MockBus;

    fn args_of(write: &(u32, Vec<u8>)) -> (u32, u32) {
        let a = u32::from_le_bytes(write.1[..4].try_into().unwrap());
        let b = u32::from_le_bytes(write.1[4..8].try_into().unwrap());
        (a, b)
    }

    #[test]
    fn page_program_sends_the_four_opcodes() {
        let chip = find("TL721X").unwrap();
        let mut session = Session::new(MockBus::new(chip.load_addr));
        let image = vec![0xA5u8; 300];
        session
            .program_flash(chip, 0, &image, false, |_| {})
            .unwrap();

        let base = chip.load_addr;
        let arg_writes: Vec<_> = session
            .bus
            .writes
            .iter()
            .filter(|(addr, data)| *addr == base + 8 && data.len() == 8)
            .cloned()
            .collect();
        let gos: Vec<u8> = session
            .bus
            .writes
            .iter()
            .filter(|(addr, data)| *addr == base + 7 && data.len() == 1 && data[0] & 0x80 != 0)
            .map(|(_, data)| data[0] & 0x7f)
            .collect();

        assert_eq!(
            gos,
            vec![CMD_START, CMD_ERASE, CMD_PROGRAM, CMD_PROGRAM, CMD_FINISH]
        );
        assert_eq!(args_of(&arg_writes[0]), (0, 0));
        assert_eq!(args_of(&arg_writes[1]), (0, 4));
        assert_eq!(args_of(&arg_writes[2]), (0, 256));
        assert_eq!(args_of(&arg_writes[3]), (256, 44));
        assert_eq!(args_of(&arg_writes[4]), (0, 300));

        let staged = session
            .bus
            .writes
            .iter()
            .find(|(addr, _)| *addr == base + 0x100)
            .unwrap();
        assert_eq!(staged.1.len(), 256);
    }

    #[test]
    fn refuses_an_unaligned_address() {
        let chip = find("B85").unwrap();
        let mut session = Session::new(MockBus::new(chip.load_addr));
        let err = session
            .program_flash(chip, 0x100, &[1, 2, 3, 4], false, |_| {})
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("4KB"), "{text}");
    }
}
