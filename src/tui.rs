use std::io::{self, Stdout, Write};

use crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use crate::chips;
use crate::cli::{self, Ctx};
use crate::config;
use crate::error::{msg, Result};

const CYAN: Color = Color::Rgb(90, 210, 220);
const AMBER: Color = Color::Rgb(230, 170, 70);
const GREEN: Color = Color::Rgb(90, 200, 130);
const DIM: Color = Color::Rgb(150, 150, 160);
const INK: Color = Color::Rgb(220, 220, 225);

struct Ui {
    log: Vec<String>,
    done: u64,
    total: u64,
    prompt: Option<Prompt>,
    boss: bool,
    boss_line: String,
    chip: String,
    firmware: String,
    home: String,
}

struct Prompt {
    title: &'static str,
    buffer: String,
    flash: bool,
}

pub fn run(mut ctx: Ctx) -> Result<()> {
    enable_raw_mode().map_err(|err| msg(format!("终端原始模式失败: {err}")))?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|err| msg(err.to_string()))?;
    let mut terminal =
        Terminal::new(CrosstermBackend::new(stdout)).map_err(|err| msg(err.to_string()))?;
    let mut ui = Ui {
        log: vec![
            "Esc 藏到命令行，那里可以输入和命令行相同的烧录命令。".into(),
            "再按 Esc 回到这个界面。Ctrl+C 退出。".into(),
        ],
        done: 0,
        total: 0,
        prompt: None,
        boss: false,
        boss_line: String::new(),
        chip: String::new(),
        firmware: String::new(),
        home: String::new(),
    };
    let result = loop {
        refresh(&ctx, &mut ui);
        if ui.boss {
            match boss_turn(&mut ctx, &mut ui) {
                Ok(true) => break Ok(()),
                Ok(false) => continue,
                Err(err) => break Err(err),
            }
        }
        if let Err(err) = terminal.draw(|frame| draw(frame, &ui)) {
            break Err(msg(err.to_string()));
        }
        let key = match event::read() {
            Ok(TermEvent::Key(key)) if key.kind == KeyEventKind::Press => key,
            Ok(_) => continue,
            Err(err) => break Err(msg(err.to_string())),
        };
        match on_key(&mut ctx, &mut terminal, &mut ui, key) {
            Ok(true) => break Ok(()),
            Ok(false) => {}
            Err(err) => push(&mut ui, err.to_string()),
        }
    };
    shutdown(terminal)?;
    result
}

fn shutdown(mut terminal: Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode().ok();
    execute!(terminal.backend_mut(), LeaveAlternateScreen).ok();
    terminal.show_cursor().ok();
    Ok(())
}

fn refresh(ctx: &Ctx, ui: &mut Ui) {
    ui.chip = match ctx.chip() {
        Ok(chip) => format!(
            "{}  type 0x{:02x}  mailbox 0x{:08x}  sws {}",
            chip.name, chip.type_id, chip.load_addr, chip.sws
        ),
        Err(_) => "未选择。按 c 切换，或 setchip TL721X".into(),
    };
    ui.home = config::bdt_home(&ctx.config, ctx.globals.bdt_home.as_deref())
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "未找到 BDT 目录".into());
    ui.firmware = ctx
        .config
        .firmware
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "未选择".into());
}

fn on_key(
    ctx: &mut Ctx,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ui: &mut Ui,
    key: KeyEvent,
) -> Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Ok(true);
    }
    if ui.prompt.is_some() {
        return prompt_key(ctx, terminal, ui, key);
    }
    match key.code {
        KeyCode::Char('q') => Ok(true),
        KeyCode::Esc => {
            enter_boss(terminal, ui)?;
            Ok(false)
        }
        KeyCode::Char('d') => {
            act(ctx, terminal, ui, &["devices".into()])?;
            Ok(false)
        }
        KeyCode::Char('f') => {
            ui.prompt = Some(Prompt {
                title: "固件路径",
                buffer: String::new(),
                flash: true,
            });
            Ok(false)
        }
        KeyCode::Char('e') => {
            ui.prompt = Some(Prompt {
                title: "擦除地址和长度，例如 0 64k",
                buffer: String::new(),
                flash: false,
            });
            Ok(false)
        }
        KeyCode::Char('a') => {
            act(ctx, terminal, ui, &["ac".into()])?;
            Ok(false)
        }
        KeyCode::Char('s') => {
            act(ctx, terminal, ui, &["sws".into()])?;
            Ok(false)
        }
        KeyCode::Char('i') => {
            act(ctx, terminal, ui, &["fi".into()])?;
            Ok(false)
        }
        KeyCode::Char('c') => {
            cycle_chip(ctx, ui)?;
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn prompt_key(
    ctx: &mut Ctx,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ui: &mut Ui,
    key: KeyEvent,
) -> Result<bool> {
    match key.code {
        KeyCode::Esc => ui.prompt = None,
        KeyCode::Enter => {
            let Some(prompt) = ui.prompt.take() else {
                return Ok(false);
            };
            let text = prompt.buffer.trim().to_string();
            if text.is_empty() {
                return Ok(false);
            }
            let mut args = vec![if prompt.flash {
                "flash".to_string()
            } else {
                "ef".to_string()
            }];
            args.extend(cli::split_line(&text));
            act(ctx, terminal, ui, &args)?;
        }
        KeyCode::Backspace => {
            if let Some(prompt) = ui.prompt.as_mut() {
                prompt.buffer.pop();
            }
        }
        KeyCode::Char(ch) => {
            if let Some(prompt) = ui.prompt.as_mut() {
                prompt.buffer.push(ch);
            }
        }
        _ => {}
    }
    Ok(false)
}

fn cycle_chip(ctx: &mut Ctx, ui: &mut Ui) -> Result<()> {
    let names: Vec<&str> = chips::names().collect();
    let current = ctx.globals.chip.as_deref().or(ctx.config.chip.as_deref());
    let next = match current.and_then(|name| {
        names
            .iter()
            .position(|item| item.eq_ignore_ascii_case(name))
    }) {
        Some(index) => names[(index + 1) % names.len()],
        None => names[0],
    };
    ctx.config.chip = Some(next.to_string());
    ctx.globals.chip = Some(next.to_string());
    config::save(&ctx.config)?;
    push(ui, format!("当前芯片 {next}"));
    Ok(())
}

fn act(
    ctx: &mut Ctx,
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    ui: &mut Ui,
    args: &[String],
) -> Result<()> {
    ui.done = 0;
    ui.total = 0;
    refresh(ctx, ui);
    let lines = {
        let ui = &mut *ui;
        cli::run_line(ctx, args, |done, total| {
            ui.done = done;
            ui.total = total;
            let _ = terminal.draw(|frame| draw(frame, ui));
        })?
    };
    for line in lines {
        push(ui, line);
    }
    Ok(())
}

fn enter_boss(terminal: &mut Terminal<CrosstermBackend<Stdout>>, ui: &mut Ui) -> Result<()> {
    disable_raw_mode().ok();
    execute!(terminal.backend_mut(), LeaveAlternateScreen).ok();
    let _ = terminal.show_cursor();
    println!();
    println!("telinkbdt 命令行。Esc 回到界面，Ctrl+C 退出。输入 shell 打开 PowerShell。");
    print_boss(&ui.boss_line);
    enable_raw_mode().map_err(|err| msg(err.to_string()))?;
    ui.boss = true;
    Ok(())
}

fn boss_turn(ctx: &mut Ctx, ui: &mut Ui) -> Result<bool> {
    let Ok(TermEvent::Key(key)) = event::read() else {
        return Ok(false);
    };
    if key.kind != KeyEventKind::Press {
        return Ok(false);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Ok(true);
    }
    match key.code {
        KeyCode::Esc => {
            ui.boss = false;
            ui.boss_line.clear();
            enable_raw_mode().ok();
            execute!(io::stdout(), EnterAlternateScreen).ok();
            Ok(false)
        }
        KeyCode::Enter => {
            let line = std::mem::take(&mut ui.boss_line);
            println!();
            if !line.trim().is_empty() {
                disable_raw_mode().ok();
                let args = cli::split_line(&line);
                match cli::run_line(ctx, &args, |done, total| {
                    if total > 0 {
                        print!("\r{done}/{total}  ");
                        let _ = io::stdout().flush();
                    }
                }) {
                    Ok(lines) => {
                        for line in &lines {
                            println!("{line}");
                        }
                        for line in lines {
                            push(ui, line);
                        }
                    }
                    Err(err) => {
                        eprintln!("{err}");
                        push(ui, err.to_string());
                    }
                }
                println!();
                enable_raw_mode().ok();
            }
            print_boss("");
            Ok(false)
        }
        KeyCode::Backspace => {
            ui.boss_line.pop();
            print_boss(&ui.boss_line);
            Ok(false)
        }
        KeyCode::Char(ch) => {
            ui.boss_line.push(ch);
            print!("{ch}");
            let _ = io::stdout().flush();
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn print_boss(line: &str) {
    print!("\r\x1b[2Ktelinkbdt> {line}");
    let _ = io::stdout().flush();
}

fn push(ui: &mut Ui, line: String) {
    for part in line.lines() {
        ui.log.push(part.to_string());
    }
    if ui.log.len() > 200 {
        let drop_n = ui.log.len() - 200;
        ui.log.drain(0..drop_n);
    }
}

fn draw(frame: &mut Frame, ui: &Ui) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5),
            Constraint::Min(6),
            Constraint::Length(3),
            Constraint::Length(3),
        ])
        .split(area);

    let header = Paragraph::new(vec![
        Line::from(Span::styled(
            " telinkbdt",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(" 芯片 ", Style::default().fg(DIM)),
            Span::styled(ui.chip.clone(), Style::default().fg(AMBER)),
        ]),
        Line::from(vec![
            Span::styled(" 固件 ", Style::default().fg(DIM)),
            Span::styled(ui.firmware.clone(), Style::default().fg(INK)),
            Span::styled("    BDT ", Style::default().fg(DIM)),
            Span::styled(ui.home.clone(), Style::default().fg(INK)),
        ]),
    ])
    .block(Block::default().borders(Borders::ALL).title(" Telink BDT "));
    frame.render_widget(header, chunks[0]);

    let start = ui.log.len().saturating_sub(log_rows(chunks[1]));
    let lines: Vec<Line> = ui.log[start..]
        .iter()
        .map(|line| Line::from(Span::styled(line.clone(), Style::default().fg(INK))))
        .collect();
    let log = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().borders(Borders::ALL).title(" 记录 "));
    frame.render_widget(log, chunks[1]);

    let ratio = if ui.total == 0 {
        0.0
    } else {
        (ui.done as f64 / ui.total as f64).clamp(0.0, 1.0)
    };
    let label = if ui.total == 0 {
        "空闲".to_string()
    } else {
        format!("{} / {}", ui.done, ui.total)
    };
    let gauge = Gauge::default()
        .block(Block::default().borders(Borders::ALL).title(" 进度 "))
        .gauge_style(Style::default().fg(GREEN))
        .ratio(ratio)
        .label(label);
    frame.render_widget(gauge, chunks[2]);

    let footer = if let Some(prompt) = &ui.prompt {
        format!(" {} > {} ", prompt.title, prompt.buffer)
    } else {
        " d 设备   f 烧录   e 擦除   a 激活   s 链路   c 换芯片   i 信息   Esc 命令行   q 退出 "
            .into()
    };
    let bar = Paragraph::new(Line::from(Span::styled(footer, Style::default().fg(CYAN))))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(bar, chunks[3]);
}

fn log_rows(area: Rect) -> usize {
    area.height.saturating_sub(2) as usize
}

pub fn plain(mut ctx: Ctx) -> Result<()> {
    println!("{}", cli::usage());
    let stdin = io::stdin();
    loop {
        print!("telinkbdt> ");
        io::stdout().flush().ok();
        let mut line = String::new();
        if stdin.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "exit" || line == "quit" {
            break;
        }
        let args = cli::split_line(line);
        match cli::run_line(&mut ctx, &args, |done, total| {
            if total > 0 && (done == total || done % 4096 == 0) {
                print!("\r{done}/{total}");
                let _ = io::stdout().flush();
            }
        }) {
            Ok(lines) => {
                println!();
                for line in lines {
                    println!("{line}");
                }
            }
            Err(err) => eprintln!("{err}"),
        }
    }
    Ok(())
}
