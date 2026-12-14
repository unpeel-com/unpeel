//! `unpeel changes`: a Git sidebar for the terminal with a Changes tab
//! (changed files and syntax-highlighted unified diffs) and a History tab
//! (commits and the files each one touched).

mod app;
mod git;
mod highlight;
mod ui;

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::PathBuf;

use app::App;
use git::Repository;

/// Help text for `unpeel changes --help`.
pub const HELP: &str = "\
unpeel changes — Git changes and commit history in the terminal

Usage:
  unpeel changes [PATH]

Shows the Git working tree that contains PATH (default: the current
directory). The Changes tab lists changed files; Enter or a click opens a
syntax-highlighted diff. The History tab lists commits and the files each one
changed. The toolbar fetches, pulls (fast-forward only), and pushes.

Keys:
  1 / 2, Tab          Changes / History tab
  Up/Down, j/k        Move; PageUp/PageDown, Home/End
  Enter               Open the selected file or commit
  Esc                 Back (clears a diff line selection first)
  click, shift-click  Select diff lines; Enter or y copies a path:line reference
  r                   Refresh; n loads older commits
  F10                 Remote actions menu
  q, Ctrl-C           Quit

Options:
      --syntax-licenses   Print the licenses of the bundled syntax definitions
  -h, --help              Print this help
";

/// Runs the Changes tool. `args` are the arguments after `changes`.
pub fn run(args: Vec<OsString>) -> Result<(), Box<dyn Error>> {
    let mut path = None;
    for argument in args {
        match argument.to_str() {
            Some("-h" | "--help") => {
                print!("{HELP}");
                return Ok(());
            }
            Some("--syntax-licenses") => {
                print_syntax_licenses()?;
                return Ok(());
            }
            Some(option) if option.starts_with('-') => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown option: {option}\n\n{HELP}"),
                )
                .into());
            }
            _ => {
                if path.replace(PathBuf::from(argument)).is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("only one PATH may be supplied\n\n{HELP}"),
                    )
                    .into());
                }
            }
        }
    }
    let start = match path {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let repository = Repository::discover(start)?;
    ui::run(App::new(repository)?)?;
    Ok(())
}

fn print_syntax_licenses() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    let result = (|| {
        writeln!(stdout, "{}", include_str!("../SYNTAX_NOTICES.txt"))?;
        for license in two_face::acknowledgement::listing().for_syntaxes() {
            writeln!(stdout, "\n{}\n{}", license.rel_path.display(), license.text)?;
        }
        stdout.flush()
    })();
    // A closed pipe (`| head`) is an ordinary way to stop reading.
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}
