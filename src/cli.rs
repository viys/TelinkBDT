use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as Proc;

use crate::chips::{self, Chip};
use crate::config::{self, Config};
use crate::error::{msg, Result};
use crate::protocol::{self, hex_dump};
use crate::session::{self, Event, Session};
use crate::transport::{self, Bus, MemAccess, MockBus};

#[derive(Clone, Debug, Default)]
pub struct Globals {
    pub plain: bool,
    pub verbose: bool,
    pub index: Option<usize>,
    pub bdt_home: Option<PathBuf>,
    pub dry_run: bool,
    pub force: bool,
    pub chip: Option<String>,
    pub mailbox: Option<u32>,
}

#[derive(Clone, Debug)]
pub enum Cmd {
    None,
    Help,
    Devices,
    SetChip(String),
    Flash {
        path: PathBuf,
        addr: Option<u32>,
    },
    WriteBytes {
        addr: u32,
        bytes: Vec<u8>,
    },
    Read {
        addr: u32,
        size: u64,
        output: Option<PathBuf>,
        /// SWS read. This is not a confirmed DUT flash-window read.
        core: bool,
    },
    Erase {
        addr: u32,
        size: u64,
    },
    CoreWrite {
        addr: u32,
        bytes: Vec<u8>,
    },
    Activate,
    Sws {
        words: Vec<String>,
    },
    Reset {
        flash: bool,
        core: bool,
    },
    Info,
    Pc,
    Shell,
    Unimplemented(String),
}

pub fn split_globals(args: &[String]) -> Result<(Globals, Vec<String>)> {
    let mut g = Globals::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let take = |i: &mut usize| -> Result<String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| msg(format!("{arg} 缺少参数")))
        };
        match arg {
            "--plain" => g.plain = true,
            "--verbose" | "-v" => g.verbose = true,
            "--dry-run" => g.dry_run = true,
            "--force" => g.force = true,
            "--help" | "-h" => rest.push("help".into()),
            "--device" | "--index" => {
                let value = take(&mut i)?;
                if arg == "--device" {
                    g.index = Some(parse_index(&value)?);
                } else {
                    g.index = Some(parse_index(&value)?);
                }
            }
            "--bdt-home" => g.bdt_home = Some(PathBuf::from(take(&mut i)?)),
            "--chip" => g.chip = Some(take(&mut i)?),
            "--mailbox" => {
                let value = take(&mut i)?;
                g.mailbox = Some(
                    protocol::parse_u32(&value)
                        .ok_or_else(|| msg(format!("无法解析地址 {value}")))?,
                );
            }
            _ => rest.push(arg.to_string()),
        }
        i += 1;
    }
    Ok((g, rest))
}

fn parse_index(text: &str) -> Result<usize> {
    text.parse()
        .map_err(|_| msg(format!("--index 需要数字，收到 {text}")))
}

pub fn parse_command(globals: &mut Globals, args: &[String]) -> Result<Cmd> {
    if args.is_empty() {
        return Ok(Cmd::None);
    }
    let mut args = args.to_vec();
    if chips::is_chip_name(&args[0]) {
        globals.chip = Some(args.remove(0));
        if args.is_empty() {
            return Ok(Cmd::None);
        }
    }
    let name = args[0].to_ascii_lowercase();
    let tail = &args[1..];
    match name.as_str() {
        "help" | "--help" | "-h" => Ok(Cmd::Help),
        "devices" | "lsusb" | "all" => Ok(Cmd::Devices),
        "setchip" => {
            let chip = tail
                .first()
                .cloned()
                .ok_or_else(|| msg("setchip 需要芯片名，例如 setchip TL721X"))?;
            Ok(Cmd::SetChip(chip))
        }
        "flash" => parse_flash(tail),
        "wf" | "writeflash" => parse_wf(tail),
        "read" | "rf" | "readflash" => parse_read(tail, false),
        "rc" | "core-read" | "readmem" => parse_read(tail, true),
        "wc" | "core-write" | "writemem" => parse_core_write(tail),
        "erase" | "ef" | "eraseflash" => parse_erase(tail),
        "ac" | "activate" => Ok(Cmd::Activate),
        "sws" | "swirespeed" => Ok(Cmd::Sws {
            words: tail.to_vec(),
        }),
        "rst" | "reset" => parse_reset(tail),
        "fi" | "info" => Ok(Cmd::Info),
        "pc" => Ok(Cmd::Pc),
        "shell" | "powershell" | "cmd" => Ok(Cmd::Shell),
        "exit" | "quit" => Ok(Cmd::None),
        other => {
            const BLOCKED: &[&str] = &[
                "ulf",
                "lf",
                "lockflash",
                "unlockflash",
                "wa",
                "ra",
                "writeanalog",
                "readanalog",
                "fwf",
                "sboot",
                "wnvm",
                "rnvm",
                "lnvm",
                "wo",
                "ro",
            ];
            if BLOCKED.contains(&other) {
                Ok(Cmd::Unimplemented(other.to_string()))
            } else {
                Err(msg(format!(
                    "未知命令 {other}。输入 help 查看命令，或直接运行进入界面。"
                )))
            }
        }
    }
}

fn parse_flash(tail: &[String]) -> Result<Cmd> {
    let parsed = parse_tail(tail, false)?;
    let path = parsed
        .input
        .or(parsed.path)
        .ok_or_else(|| msg("flash 需要固件路径，例如 flash app.bin"))?;
    Ok(Cmd::Flash {
        path,
        addr: parsed.addr,
    })
}

fn parse_wf(tail: &[String]) -> Result<Cmd> {
    let parsed = parse_tail(tail, true)?;
    let addr = parsed.addr.unwrap_or(0);
    if let Some(path) = parsed.input.or(parsed.path) {
        return Ok(Cmd::Flash {
            path,
            addr: Some(addr),
        });
    }
    if parsed.bytes.is_empty() {
        return Err(msg("wf 需要 -i 固件或一串字节，例如 wf 0 -i app.bin"));
    }
    Ok(Cmd::WriteBytes {
        addr,
        bytes: parsed.bytes,
    })
}

fn parse_read(tail: &[String], core: bool) -> Result<Cmd> {
    let parsed = parse_tail(tail, true)?;
    let addr = parsed
        .addr
        .ok_or_else(|| msg("读取需要地址，例如 rf 0 -s 16"))?;
    let size = parsed.size.unwrap_or(if core { 4 } else { 16 });
    Ok(Cmd::Read {
        addr,
        size,
        output: parsed.output,
        core,
    })
}

fn parse_core_write(tail: &[String]) -> Result<Cmd> {
    let parsed = parse_tail(tail, true)?;
    let addr = parsed
        .addr
        .ok_or_else(|| msg("wc 需要地址，例如 wc 0x80140822 e7"))?;
    let bytes = if let Some(path) = parsed.input {
        fs::read(&path)?
    } else {
        parsed.bytes
    };
    if bytes.is_empty() {
        return Err(msg("wc 需要写入的字节"));
    }
    Ok(Cmd::CoreWrite { addr, bytes })
}

fn parse_erase(tail: &[String]) -> Result<Cmd> {
    let parsed = parse_tail(tail, true)?;
    let addr = parsed.addr.unwrap_or(0);
    let size = parsed.size.unwrap_or(protocol::SECTOR as u64);
    Ok(Cmd::Erase { addr, size })
}

fn parse_reset(tail: &[String]) -> Result<Cmd> {
    let parsed = parse_tail(tail, false)?;
    if !parsed.flash && !parsed.core {
        return Err(msg("rst 需要 -f（复位 flash 控制器）或 -c（从 SRAM 启动）"));
    }
    Ok(Cmd::Reset {
        flash: parsed.flash,
        core: parsed.core,
    })
}

struct Tail {
    addr: Option<u32>,
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    path: Option<PathBuf>,
    size: Option<u64>,
    flash: bool,
    core: bool,
    unlock: bool,
    bytes: Vec<u8>,
}

fn parse_tail(tokens: &[String], take_addr: bool) -> Result<Tail> {
    let mut tail = Tail {
        addr: None,
        input: None,
        output: None,
        path: None,
        size: None,
        flash: false,
        core: false,
        unlock: false,
        bytes: Vec::new(),
    };
    let mut i = 0;
    if take_addr {
        if let Some(first) = tokens.first() {
            if let Some(addr) = protocol::parse_u32(first) {
                tail.addr = Some(addr);
                i = 1;
            }
        }
    }
    while i < tokens.len() {
        let token = tokens[i].as_str();
        match token {
            "-i" | "--input" => {
                i += 1;
                let path = tokens.get(i).ok_or_else(|| msg("-i 缺少文件"))?;
                tail.input = Some(PathBuf::from(path));
            }
            "-o" | "--output" => {
                i += 1;
                let path = tokens.get(i).ok_or_else(|| msg("-o 缺少文件"))?;
                tail.output = Some(PathBuf::from(path));
            }
            "-s" | "--size" => {
                i += 1;
                let text = tokens.get(i).ok_or_else(|| msg("-s 缺少长度"))?;
                tail.size = Some(
                    protocol::parse_size(text)
                        .ok_or_else(|| msg(format!("无法解析长度 {text}")))?,
                );
            }
            "--addr" => {
                i += 1;
                let text = tokens.get(i).ok_or_else(|| msg("--addr 缺少地址"))?;
                tail.addr = Some(
                    protocol::parse_u32(text).ok_or_else(|| msg(format!("无法解析地址 {text}")))?,
                );
            }
            "-e" => {}
            "-f" => tail.flash = true,
            "-c" => tail.core = true,
            "-u" => tail.unlock = true,
            "-p" | "-b" | "-d" => {
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(msg(format!("未知选项 {other}")));
            }
            other => {
                if let Some(byte) = parse_byte(other) {
                    tail.bytes.push(byte);
                } else if tail.input.is_none() && tail.path.is_none() {
                    tail.path = Some(PathBuf::from(other));
                } else {
                    return Err(msg(format!("无法识别参数 {other}")));
                }
            }
        }
        i += 1;
    }
    if tail.unlock {
        return Err(msg(unimplemented_text("unlock")));
    }
    Ok(tail)
}

fn parse_byte(text: &str) -> Option<u8> {
    let text = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    if text.len() == 1 || text.len() == 2 {
        u8::from_str_radix(text, 16).ok()
    } else {
        None
    }
}

pub fn usage() -> &'static str {
    "\
telinkbdt — Telink 命令行烧录器（BDT 5.9.6）

  telinkbdt                         全屏界面，Esc 藏到命令行，q 退出
  telinkbdt --plain                 普通逐行模式
  telinkbdt TL721X wf 0 -i app.bin  按官方写法烧录
  telinkbdt flash app.bin --chip B85
  telinkbdt devices
  telinkbdt --dry-run TL721X wf 0 -i app.bin

命令
  devices, lsusb          列出 EVK
  setchip NAME            记住芯片型号
  wf, flash               擦除并写入 flash
  rf, read                按地址做 SWS 读取（不是已确认的 flash 窗口读）
  wc, rc                  写 / 读内核地址
  ef, erase               按 4KB 扇区擦除
  ac                      绿色灯发 EVK 激活命令，然后读芯片 id
  sws [b0 10 b0 10]       做链路测试。速度口令只打印，不会猜寄存器
  rst -f | rst -c         复位 flash 控制器，或按配置从 SRAM 启动
  fi, pc                  读芯片 id，读 PC
  help

全局选项
  --chip NAME  --index N  --bdt-home PATH  --mailbox ADDR
  --verbose    --dry-run  --force  --plain

绿色灯走 Windows 打印机驱动，蓝色灯走 WinUSB。两种都能打开。
ulf / lf / wa / ra / fwf / sboot / nvm 的操作码没有从 TC.exe 里确认，不会发送。
"
}

pub fn unimplemented_text(name: &str) -> String {
    format!(
        "{name} 的操作码没有在 TC.exe 里确认，telinkbdt 不会猜一个发出去。\
         这个操作请用 BDT 目录下的 TGui\\cmd_tool\\TC.exe。"
    )
}

pub struct Ctx {
    pub config: Config,
    pub globals: Globals,
}

impl Ctx {
    pub fn chip(&self) -> Result<Chip> {
        let name = self
            .globals
            .chip
            .as_deref()
            .or(self.config.chip.as_deref())
            .ok_or_else(|| {
                msg("还没有选择芯片。用 setchip TL721X，或把型号放在命令前面：telinkbdt TL721X wf ...")
            })?;
        let mut chip = *chips::find(name).ok_or_else(|| {
            msg(format!(
                "不认识芯片 {name}。可用: {}",
                chips::names().collect::<Vec<_>>().join(" ")
            ))
        })?;
        if let Some(mailbox) = self.globals.mailbox {
            chip.load_addr = mailbox;
        }
        Ok(chip)
    }

    pub fn home(&self) -> Result<PathBuf> {
        config::bdt_home(&self.config, self.globals.bdt_home.as_deref()).ok_or_else(|| {
            msg("找不到 BDT 目录。用 --bdt-home 指到 release_v5.9.6，或设置 TELINKBDT_HOME。")
        })
    }
}

pub fn execute<F>(ctx: &mut Ctx, cmd: &Cmd, mut progress: F) -> Result<Vec<String>>
where
    F: FnMut(u64, u64),
{
    match cmd {
        Cmd::None | Cmd::Help => Ok(vec![usage().trim_end().to_string()]),
        Cmd::Devices => {
            if ctx.globals.dry_run {
                return Ok(vec!["dry-run：不打开 USB。".into()]);
            }
            let list = transport::list_evks()?;
            if list.is_empty() {
                return Err(msg(
                    "没有找到 Telink EVK（VID 248A）。绿色灯是打印机驱动，蓝色灯是 WinUSB。",
                ));
            }
            Ok(list
                .iter()
                .enumerate()
                .map(|(i, id)| format!("[{i}] {id}"))
                .collect())
        }
        Cmd::SetChip(name) => {
            if chips::find(name).is_none() {
                return Err(msg(format!("不认识芯片 {name}")));
            }
            ctx.config.chip = Some(name.clone());
            ctx.globals.chip = Some(name.clone());
            config::save(&ctx.config)?;
            Ok(vec![format!("当前芯片设为 {name}")])
        }
        Cmd::Unimplemented(name) => Err(msg(unimplemented_text(name))),
        Cmd::Shell => Ok(vec!["shell".into()]),
        other => dispatch(ctx, other, &mut progress),
    }
}

fn dispatch<F>(ctx: &mut Ctx, cmd: &Cmd, progress: &mut F) -> Result<Vec<String>>
where
    F: FnMut(u64, u64),
{
    let chip = ctx.chip()?;
    if let Cmd::Flash { path, addr } = cmd {
        ctx.config.firmware = Some(path.clone());
        if let Some(addr) = addr {
            ctx.config.address = Some(format!("0x{addr:x}"));
        }
        let _ = config::save(&ctx.config);
    }
    if ctx.globals.dry_run {
        let bus = MockBus::new(chip.load_addr);
        let mut session = Session::new(bus);
        session.verbose = ctx.globals.verbose;
        let mut lines = vec![format!(
            "dry-run：不打开 USB。芯片 {} type 0x{:02x}，mailbox 0x{:08x}",
            chip.name, chip.type_id, chip.load_addr
        )];
        run_on(ctx, &chip, &mut session, cmd, progress, &mut lines)?;
        lines.push("dry-run 结束，没有打开 USB，也没有写芯片。".into());
        return Ok(lines);
    }
    let bus = Bus::open(ctx.globals.index, ctx.globals.verbose)?;
    let mut session = Session::new(bus);
    session.verbose = ctx.globals.verbose;
    let mut lines = Vec::new();
    run_on(ctx, &chip, &mut session, cmd, progress, &mut lines)?;
    if ctx.globals.verbose {
        lines.extend(session.bus.log().iter().cloned());
    }
    Ok(lines)
}

fn run_on<T: MemAccess, F>(
    ctx: &Ctx,
    chip: &Chip,
    session: &mut Session<T>,
    cmd: &Cmd,
    progress: &mut F,
    lines: &mut Vec<String>,
) -> Result<()>
where
    F: FnMut(u64, u64),
{
    match cmd {
        Cmd::Flash { path, addr } => {
            let addr = resolve_addr(ctx, *addr);
            let image = fs::read(path)
                .map_err(|err| msg(format!("读固件 {} 失败: {err}", path.display())))?;
            lines.push(format!(
                "{}  {} 字节，烧到 0x{addr:08x}",
                path.display(),
                image.len()
            ));
            prepare_dut(ctx, chip, session, lines)?;
            program(ctx, chip, session, addr, &image, progress, lines)?;
        }
        Cmd::WriteBytes { addr, bytes } => {
            lines.push(format!("烧入 {} 个字节到 0x{addr:08x}", bytes.len()));
            prepare_dut(ctx, chip, session, lines)?;
            program(ctx, chip, session, *addr, bytes, progress, lines)?;
        }
        Cmd::Erase { addr, size } => {
            let len = u32::try_from(*size).map_err(|_| msg("擦除长度太大"))?;
            lines.push(format!("擦除 0x{addr:08x} 起 {size} 字节"));
            prepare_dut(ctx, chip, session, lines)?;
            session.erase_span(chip, *addr, len, ctx.globals.force, |event| match event {
                Event::Log(text) => lines.push(text),
                Event::Progress { done, total } => progress(done, total),
            })?;
        }
        Cmd::Read {
            addr,
            size,
            output,
            core: _,
        } => {
            let len = usize::try_from(*size).map_err(|_| msg("读取长度太大"))?;
            lines.push(
                "这是 SWS read_mem，不是已确认的 DUT flash 窗口读取。地址必须是内核能直接读到的映射。".into(),
            );
            let data = session.read_bytes(chip, *addr, len)?;
            emit_read(*addr, &data, output.as_deref(), lines)?;
        }
        Cmd::CoreWrite { addr, bytes } => {
            session.write_bytes(chip, *addr, bytes)?;
            lines.push(format!("已写入 {} 字节到 0x{addr:08x}", bytes.len()));
        }
        Cmd::Activate | Cmd::Sws { .. } | Cmd::Info => {
            if let Cmd::Sws { words } = cmd {
                if !words.is_empty() {
                    lines.push(format!(
                        "SWS 口令 {} 已记下。官方芯片口令是 {}。速度寄存器的写包没有确认，这里只做 id 读取。",
                        words.join(" "),
                        chip.sws
                    ));
                } else {
                    lines.push(format!("链路测试。官方 SWS 口令是 {}。", chip.sws));
                }
            }
            if matches!(cmd, Cmd::Activate) {
                session.bus.activate(chip.type_id)?;
            }
            if let Some(stall) = chip.stall {
                if matches!(cmd, Cmd::Activate) {
                    session.apply(chip, stall)?;
                    lines.push(format!("已写暂停字节到 0x{:08x}", stall.addr));
                }
            }
            let id = session.check_link(chip, ctx.globals.force)?;
            if matches!(cmd, Cmd::Activate) {
                lines.push("激活完成。".into());
            }
            lines.push(format!("芯片 id 0x{id:04x} @ 0x{:08x}", chip.pid_addr));
        }
        Cmd::Reset { flash, core } => {
            if *core {
                if chip.run.is_empty() {
                    return Err(msg(format!(
                        "{} 没有确认过的 SRAM 启动序列，rst -c 不会猜寄存器。",
                        chip.name
                    )));
                }
                for step in chip.run {
                    session.apply(chip, *step)?;
                }
                lines.push("已按芯片配置执行 SRAM 启动序列".into());
            }
            if *flash {
                let Some(reset) = chip.reset_flash else {
                    return Err(msg(format!(
                        "{} 没有确认过的 flash 复位寄存器，rst -f 不会猜。",
                        chip.name
                    )));
                };
                session.apply(chip, reset)?;
                lines.push(format!("已写 flash 复位到 0x{:08x}", reset.addr));
            }
        }
        Cmd::Pc => {
            let Some(addr) = chip.pc_addr else {
                return Err(msg(format!("{} 没有确认过的 PC 寄存器。", chip.name)));
            };
            let raw = session.read_bytes(chip, addr, 4)?;
            let pc = u32::from_le_bytes(raw.as_slice().try_into().unwrap_or([0; 4]));
            lines.push(format!("PC 0x{pc:08x}  （读自 0x{addr:08x}）"));
        }
        _ => {}
    }
    Ok(())
}

fn resolve_addr(ctx: &Ctx, addr: Option<u32>) -> u32 {
    if let Some(addr) = addr {
        return addr;
    }
    ctx.config
        .address
        .as_deref()
        .and_then(protocol::parse_u32)
        .unwrap_or(0)
}

fn prepare_dut<T: MemAccess>(
    ctx: &Ctx,
    chip: &Chip,
    session: &mut Session<T>,
    lines: &mut Vec<String>,
) -> Result<()> {
    session.bus.activate(chip.type_id)?;
    let home = match ctx.home() {
        Ok(home) => home,
        Err(err) => {
            lines.push(err.to_string());
            lines.push("没有 DUT 固件可加载，仍会向 mailbox 发命令。".into());
            return Ok(());
        }
    };
    let Some(path) = config::find_dut(&home, chip.dut_bin) else {
        lines.push(format!(
            "在 {} 里没有找到 {}。仍会向 mailbox 0x{:08x} 发命令，超时就说明 DUT 没在跑。",
            home.display(),
            chip.dut_bin,
            chip.load_addr
        ));
        return Ok(());
    };
    let image = fs::read(&path)?;
    lines.push(format!("DUT {}", path.display()));
    let mut push = |event: Event| {
        if let Event::Log(text) = event {
            lines.push(text);
        }
    };
    session::load_dut(session, chip, &image, &mut push)?;
    Ok(())
}

fn program<T: MemAccess, F>(
    ctx: &Ctx,
    chip: &Chip,
    session: &mut Session<T>,
    addr: u32,
    image: &[u8],
    progress: &mut F,
    lines: &mut Vec<String>,
) -> Result<()>
where
    F: FnMut(u64, u64),
{
    session.program_flash(chip, addr, image, ctx.globals.force, |event| match event {
        Event::Log(text) => lines.push(text),
        Event::Progress { done, total } => progress(done, total),
    })
}

pub fn spawn_shell() -> Result<()> {
    let mut child = Proc::new("powershell.exe")
        .arg("-NoLogo")
        .spawn()
        .map_err(|err| msg(format!("无法启动 powershell: {err}")))?;
    child.wait()?;
    Ok(())
}

pub fn split_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = false;
    for ch in line.chars() {
        match ch {
            '"' => quote = !quote,
            ch if ch.is_whitespace() && !quote => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            ch => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Run one command line. Globals on the line merge into `ctx`.
pub fn run_line<F>(ctx: &mut Ctx, args: &[String], progress: F) -> Result<Vec<String>>
where
    F: FnMut(u64, u64),
{
    let (g, rest) = split_globals(args)?;
    if g.verbose {
        ctx.globals.verbose = true;
    }
    if g.dry_run {
        ctx.globals.dry_run = true;
    }
    if g.force {
        ctx.globals.force = true;
    }
    if g.plain {
        ctx.globals.plain = true;
    }
    if let Some(index) = g.index {
        ctx.globals.index = Some(index);
    }
    if let Some(home) = g.bdt_home {
        ctx.globals.bdt_home = Some(home);
    }
    if let Some(mailbox) = g.mailbox {
        ctx.globals.mailbox = Some(mailbox);
    }
    if let Some(chip) = g.chip {
        ctx.globals.chip = Some(chip);
    }
    let cmd = parse_command(&mut ctx.globals, &rest)?;
    if matches!(cmd, Cmd::Shell) {
        spawn_shell()?;
        return Ok(vec!["已从 shell 返回".into()]);
    }
    execute(ctx, &cmd, progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_write_line_parses() {
        let args = ["TL721X", "wf", "0", "-i", "app.bin"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let (mut g, rest) = split_globals(&args).unwrap();
        let cmd = parse_command(&mut g, &rest).unwrap();
        match cmd {
            Cmd::Flash { path, addr } => {
                assert_eq!(path, PathBuf::from("app.bin"));
                assert_eq!(addr, Some(0));
                assert_eq!(g.chip.as_deref(), Some("TL721X"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn inline_bytes_and_size() {
        let args = ["wf", "0x1000", "01", "02", "0a", "ff", "-s", "4"]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let (mut g, rest) = split_globals(&args).unwrap();
        let cmd = parse_command(&mut g, &rest).unwrap();
        match cmd {
            Cmd::WriteBytes { addr, bytes } => {
                assert_eq!(addr, 0x1000);
                assert_eq!(bytes, vec![1, 2, 0x0a, 0xff]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

pub fn emit_read(
    addr: u32,
    data: &[u8],
    output: Option<&Path>,
    lines: &mut Vec<String>,
) -> Result<()> {
    if let Some(path) = output {
        fs::write(path, data)?;
        lines.push(format!("已写入 {} （{} 字节）", path.display(), data.len()));
        return Ok(());
    }
    if data.len() >= 1024 {
        let path = PathBuf::from(format!("read_{addr:08x}.bin"));
        fs::write(&path, data)?;
        lines.push(format!(
            "读取 {} 字节，已写入 {}",
            data.len(),
            path.display()
        ));
        return Ok(());
    }
    lines.push(hex_dump(data));
    Ok(())
}
