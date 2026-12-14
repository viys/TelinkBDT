use std::env;
use std::io::IsTerminal;
use std::process::ExitCode;

use telinkbdt::cli::{self, Cmd, Ctx};
use telinkbdt::config;
use telinkbdt::error::Error;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<(), Error> {
    let args: Vec<String> = env::args().skip(1).collect();
    let (globals, rest) = cli::split_globals(&args)?;
    let mut ctx = Ctx {
        config: config::load(),
        globals,
    };
    let cmd = cli::parse_command(&mut ctx.globals, &rest)?;
    if matches!(cmd, Cmd::Help) {
        println!("{}", cli::usage());
        return Ok(());
    }
    if matches!(cmd, Cmd::None) {
        let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        if !interactive {
            println!("{}", cli::usage());
            return Ok(());
        }
        if ctx.globals.plain {
            return telinkbdt::tui::plain(ctx);
        }
        return telinkbdt::tui::run(ctx);
    }
    let lines = cli::execute(&mut ctx, &cmd, |done, total| {
        if total > 0 {
            print!("\r{done}/{total}  ");
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
    })?;
    println!();
    for line in lines {
        println!("{line}");
    }
    Ok(())
}
