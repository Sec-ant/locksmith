//! Command-line adapters for the in-memory locksmith library.
use std::{env, ffi::OsString, process::ExitCode};

use args::{Cli, Command};
use clap::{CommandFactory, FromArgMatches, error::ErrorKind};
use status::{ExitStatus, UsageError, error_status};
use ui::{ColorChoice, Ui};

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod args;
mod commands;
mod git;
mod hooks;
mod lock_inputs;
mod policy;
mod registry;
mod resolution;
mod status;
mod ui;
mod workspace;

/// Pre-scan argv for `--color <WHEN>` / `--color=<WHEN>` so clap's own help and parse
/// diagnostics honor the requested color mode before full argument parsing succeeds.
fn prescan_color_choice(args: &[OsString]) -> ColorChoice {
    let mut choice = ColorChoice::Auto;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let Some(s) = arg.to_str() else {
            continue;
        };
        if s == "--" {
            break;
        }
        let value = if let Some(v) = s.strip_prefix("--color=") {
            Some(v)
        } else if s == "--color" {
            iter.next().and_then(|v| v.to_str())
        } else {
            None
        };
        if let Some(v) = value {
            match v {
                "auto" => choice = ColorChoice::Auto,
                "always" => choice = ColorChoice::Always,
                "never" => choice = ColorChoice::Never,
                _ => {}
            }
        }
    }
    choice
}

fn main() -> ExitCode {
    let raw_args: Vec<OsString> = env::args_os().collect();
    let pre_color = prescan_color_choice(&raw_args);
    let matches = match Cli::command()
        .color(pre_color.to_clap())
        .try_get_matches_from(&raw_args)
    {
        Ok(matches) => matches,
        Err(err) => {
            let code = match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => ExitCode::SUCCESS,
                _ => ExitCode::from(2),
            };
            let _ = err.print();
            return code;
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return ExitCode::from(2);
        }
    };

    let ui = Ui::new(cli.color, cli.quiet, cli.verbose);

    let Some(command) = cli.command else {
        let _ = Cli::command().color(cli.color.to_clap()).print_long_help();
        return ExitCode::SUCCESS;
    };

    if let Some(dir) = &cli.directory
        && let Err(err) = env::set_current_dir(dir)
    {
        ui.error(format!("{}: {err}", dir.display()));
        return ExitCode::from(2);
    }

    let workspace_root = match &cli.workspace_root {
        Some(dir) => match std::fs::canonicalize(dir) {
            Ok(path) if path.is_dir() => Some(path),
            Ok(_) => {
                ui.error(format!("{}: not a directory", dir.display()));
                return ExitCode::from(2);
            }
            Err(err) => {
                ui.error(format!("{}: {err}", dir.display()));
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let validating = matches!(command, Command::Validate(_));
    let result = commands::run(command, workspace_root.as_deref(), &ui);
    #[cfg(feature = "bench-profile")]
    for (component, elapsed) in locksmith::profile::take_samples() {
        eprintln!("locksmith-profile\t{component}\t{}", elapsed.as_nanos());
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if let Some(status) = error.downcast_ref::<ExitStatus>() {
                return ExitCode::from(status.0);
            }
            if error.downcast_ref::<UsageError>().is_some() {
                ui.error(&*error);
                ui.hint("pass --help for usage information");
                return ExitCode::from(2);
            }
            ui.print_error(&*error);
            ExitCode::from(error_status(error.as_ref(), validating))
        }
    }
}
