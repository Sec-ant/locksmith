use std::{
    error::Error,
    fs,
    io::{self, ErrorKind, Write},
    path::Path,
};

use clap::CommandFactory;
use clap_complete::Generator;
use clap_mangen::Man;

use crate::{
    args::{Cli, Command, DriverCommand, MergeMode, OutputModeArgs},
    lockfiles::write_atomic,
    status::{ExitStatus, Result, UsageError},
    ui::Ui,
};

mod converge;
mod driver;
mod inspect;
mod merge;
mod repair;
mod validate;

fn lockfile_parent(file: &Path) -> &Path {
    file.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn run(command: Command, workspace_root: Option<&Path>, ui: &Ui) -> Result<()> {
    match command {
        Command::Merge(args) => match args.into_mode().map_err(UsageError)? {
            MergeMode::Files {
                files,
                canonical,
                output,
            } => {
                let refs = [&files[0], &files[1], &files[2]];
                let [base, ours, theirs] = crate::lockfiles::read_three(refs, [None; 3], None)
                    .map_err(|e| e as Box<dyn Error>)?;
                let result = locksmith::merge(&base, &ours, &theirs, None)?;
                emit_yaml(
                    &result.to_yaml(locksmith::FormatOptions {
                        canonical,
                        pnpm_major: None,
                    })?,
                    output.as_deref(),
                    ui,
                )
            }
            MergeMode::Workspace {
                files,
                context,
                allow_network,
                canonical,
                output,
            } => {
                let refs = [&files[0], &files[1], &files[2]];
                let (result, pnpm_major) = merge::from_file(refs, &context, allow_network, ui)?;
                emit_yaml(
                    &result.to_yaml(locksmith::FormatOptions {
                        canonical,
                        pnpm_major,
                    })?,
                    output.as_deref(),
                    ui,
                )
            }
        },
        Command::Converge(args) => converge::run(&args, workspace_root, ui),
        Command::Repair(args) => {
            let standalone = args.context.is_some()
                && args
                    .reference
                    .as_ref()
                    .is_some_and(|path| Path::new(path).is_file());
            let reference = args.reference.as_deref().unwrap_or("HEAD");
            let (original, result, pnpm_major) = match &args.context {
                Some(context) => repair::from_file(
                    reference,
                    standalone,
                    context,
                    args.allow_network,
                    args.no_orphans,
                    workspace_root,
                    ui,
                )?,
                None => repair::run(
                    reference,
                    args.allow_network,
                    args.no_orphans,
                    workspace_root,
                    ui,
                )?,
            };
            let yaml = result.to_yaml(locksmith::FormatOptions {
                canonical: args.canonical,
                pnpm_major,
            })?;
            let (old_label, target, check_msg, repair_ref) = if standalone {
                (
                    reference.to_owned(),
                    Path::new(reference),
                    format!(
                        "{} needs repair (re-run with --diff to inspect, then write the repaired lockfile)",
                        reference
                    ),
                    None,
                )
            } else {
                (
                    format!("{reference}:pnpm-lock.yaml"),
                    Path::new("pnpm-lock.yaml"),
                    format!(
                        "{}:pnpm-lock.yaml needs repair (re-run with --diff to inspect, then write and commit the repaired lockfile)",
                        reference
                    ),
                    Some(reference),
                )
            };
            emit_transformed(
                &original,
                &yaml,
                &old_label,
                "repaired/pnpm-lock.yaml",
                target,
                &args.output_mode,
                None,
                &check_msg,
                repair_ref,
                ui,
            )
        }
        Command::Validate(args) => validate::run(&args, workspace_root, ui),
        Command::Inspect(args) => {
            let json = args.is_json();
            inspect::run(&args.file, args.pnpm_version, json, workspace_root, ui)
        }
        Command::Driver(args) => match args.command {
            DriverCommand::Setup(setup) => driver::setup(&setup, workspace_root, ui),
            DriverCommand::Run(args) => driver::run(&args, workspace_root, ui),
        },
        Command::Completions(args) => {
            let mut cmd = Cli::command();
            cmd.set_bin_name("locksmith");
            cmd.build();
            args.shell.try_generate(&cmd, &mut io::stdout().lock())?;
            Ok(())
        }
        Command::Man(args) => {
            let root = Cli::command();
            let target = match args.command.as_deref() {
                None => root,
                Some(name) => root
                    .find_subcommand(name)
                    .cloned()
                    .ok_or_else(|| UsageError(format!("unknown subcommand '{name}'")))?,
            };
            Man::new(target).render(&mut io::stdout().lock())?;
            Ok(())
        }
    }
}

fn emit_yaml(yaml: &str, output: Option<&Path>, ui: &Ui) -> Result<()> {
    match output {
        Some(path) => {
            write_atomic(path, yaml.as_bytes())?;
            ui.verbose(format!("wrote {}", path.display()));
            Ok(())
        }
        None => {
            io::stdout().lock().write_all(yaml.as_bytes())?;
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_transformed(
    original: &str,
    yaml: &str,
    old_label: &str,
    new_label: &str,
    default_target: &Path,
    mode: &OutputModeArgs,
    checked: Option<crate::lockfiles::WriteTarget>,
    check_message: &str,
    repair_ref: Option<&str>,
    ui: &Ui,
) -> Result<()> {
    if mode.check {
        if original == yaml {
            return Ok(());
        }
        ui.error(check_message);
        return Err(Box::new(ExitStatus(1)));
    }
    if mode.diff {
        if original != yaml {
            let mut out = io::stdout().lock();
            ui.write_unified_diff(&mut out, old_label, original, new_label, yaml)?;
        }
        return Ok(());
    }
    let verify = || -> Result<()> {
        if !mode.write {
            return Ok(());
        }
        match fs::read_to_string(default_target) {
            Ok(worktree) if worktree != original => {
                let source = repair_ref
                    .map(|reference| format!("{reference}:pnpm-lock.yaml"))
                    .unwrap_or_else(|| "the initial worktree lockfile".into());
                return Err(format!(
                    "{} changed on disk (differs from {source}); use --output FILE instead of --write to avoid overwriting worktree changes",
                    default_target.display()
                )
                .into());
            }
            Ok(_) => {}
            // Only a repair from Git has a source independent of this file.
            Err(e) if e.kind() == ErrorKind::NotFound && repair_ref.is_some() => {}
            Err(e) => return Err(format!("{}: {e}", default_target.display()).into()),
        }
        if let Some(target) = &checked {
            target.check_owner(default_target)?;
        }
        Ok(())
    };
    let action = if mode.write { "updated" } else { "wrote" };
    if let Some(path) = mode
        .output
        .as_deref()
        .or(mode.write.then_some(default_target))
    {
        match &checked {
            Some(target) => target.publish(yaml.as_bytes(), &[], verify)?,
            None => {
                verify()?;
                write_atomic(path, yaml.as_bytes())?;
            }
        }
        ui.verbose(format!("{action} {}", path.display()));
        Ok(())
    } else {
        emit_yaml(yaml, None, ui)
    }
}
