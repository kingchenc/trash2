//! `trash2`: puts files and folders into the system's bin, on the command line.

mod bin;
mod text;

use std::{
    ffi::OsString,
    io::{self, ErrorKind, Write},
    path::PathBuf,
    process::ExitCode,
};

use lexopt::{
    Arg::{Long, Short, Value},
    Parser,
};

const HELP: &str = "\
Puts files and folders into the system's bin, from where they can come back.

  trash2 <path>...             put them into the bin
  trash2 --list [<word>...]    what is in the bin, the newest first; with words,
                               only what has all of them in its path
  trash2 --restore <path>...   bring back what was last put there from that path
  trash2 --purge <path>...     delete that for good; asks before each

Options:
  -r, -R, --recursive   taken as rm has it, and not needed: a folder goes whole
  -f, --force           what is not there is no error; nothing else changes, and
                        nothing is ever deleted for good instead
      --home-trash      Linux, BSD: into the bin of the home folder, also from
                        another drive; from there it is copied
      --elevate         Windows: where a file needs administrator rights, have
                        Windows ask for them, once for all files
      --yes             with --purge: do not ask
      --json            answer in JSON
  -h, --help            this help
  -V, --version         the version
  --                    all that follows are paths

Everything but a path is an option, so `trash2 list` trashes a file called list.
On macOS --list, --restore and --purge are not there: Apple has no function for
them. Finder shows the bin, and offers Put Back on some versions of macOS.

The exit code is 0 if all went well, 1 if something did not, and 2 if the
command was not understood. Then nothing was done.
";

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Trash,
    List,
    Restore,
    Purge,
    Help,
    Version,
}

struct Request {
    command: Command,
    force: bool,
    #[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
    home_trash: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    elevate: bool,
    yes: bool,
    json: bool,
    /// Paths, or for the list words.
    operands: Vec<OsString>,
}

fn parse(mut arguments: Parser) -> Result<Request, String> {
    let mut command = None;
    let (mut recursive, mut force, mut home_trash, mut elevate) = (false, false, false, false);
    let (mut yes, mut json) = (false, false);
    let mut operands = Vec::new();
    while let Some(argument) = arguments.next().map_err(|error| text::clean(&error.to_string()))? {
        let chosen = match argument {
            Value(operand) => {
                operands.push(operand);
                continue;
            }
            Short('h') | Long("help") => Command::Help,
            Short('V') | Long("version") => Command::Version,
            Long("list") => Command::List,
            Long("restore") => Command::Restore,
            Long("purge") => Command::Purge,
            Short('r' | 'R') | Long("recursive") => {
                recursive = true;
                continue;
            }
            Short('f') | Long("force") => {
                force = true;
                continue;
            }
            Long("home-trash") => {
                home_trash = true;
                continue;
            }
            Long("elevate") => {
                elevate = true;
                continue;
            }
            Long("yes") => {
                yes = true;
                continue;
            }
            Long("json") => {
                json = true;
                continue;
            }
            other => return Err(text::clean(&other.unexpected().to_string())),
        };
        // Who asks for help gets it, whatever else stands there.
        if matches!(chosen, Command::Help | Command::Version) {
            return Ok(Request { command: chosen, force, home_trash, elevate, yes, json, operands });
        }
        if command.replace(chosen).is_some_and(|before| before != chosen) {
            return Err("--list, --restore and --purge do not go together".into());
        }
    }
    let command = command.unwrap_or(Command::Trash);
    if (recursive || force || home_trash || elevate) && command != Command::Trash {
        return Err("-r, -f, --home-trash and --elevate are only for putting something into the bin".into());
    }
    if elevate && cfg!(not(windows)) {
        return Err("--elevate is only for Windows: elsewhere there is sudo".into());
    }
    if home_trash && cfg!(any(windows, target_os = "macos")) {
        return Err("--home-trash is only for Linux and BSD: here every drive has its own bin".into());
    }
    if yes && command != Command::Purge {
        return Err("--yes is only for --purge".into());
    }
    // As with rm: no path is an error, but not with -f.
    if operands.is_empty() && command != Command::List && !force {
        return Err("no path is given".into());
    }
    Ok(Request { command, force, home_trash, elevate, yes, json, operands })
}

fn main() -> ExitCode {
    // Before anything else: in a second start with administrator rights nothing after it runs.
    #[cfg(windows)]
    let elevation = trash2::Elevation::at_start();
    #[cfg(not(windows))]
    let elevation = ();
    let request = match parse(Parser::from_env()) {
        Ok(request) => request,
        Err(error) => {
            complain(&format!("trash2: {error}\nHow it is used: trash2 --help"));
            return ExitCode::from(2);
        }
    };
    let (answer, all_well) = match request.command {
        Command::Help => (HELP.to_owned(), true),
        Command::Version => (concat!("trash2 ", env!("CARGO_PKG_VERSION"), "\n").to_owned(), true),
        Command::List => list(&request),
        _ => change(&request, elevation),
    };
    match io::stdout().write_all(answer.as_bytes()).and_then(|()| io::stdout().flush()) {
        Ok(()) => {}
        // Whoever reads it has seen enough, `head` for one.
        Err(error) if error.kind() == ErrorKind::BrokenPipe => {}
        Err(error) => {
            complain(&format!("trash2: the answer cannot be written: {error}"));
            return ExitCode::from(1);
        }
    }
    ExitCode::from(u8::from(!all_well))
}

fn list(request: &Request) -> (String, bool) {
    let entries = match bin::list(&request.operands) {
        Ok(entries) => entries,
        Err(error) => {
            complain(&format!("trash2: {error}"));
            return (String::new(), false);
        }
    };
    let answer = if request.json {
        text::json_list(entries.iter().map(|entry| {
            let deleted = entry.deleted.map_or("null".to_owned(), |time| time.to_string());
            format!("{}, \"deleted\": {deleted}", text::json_path(&entry.path))
        }))
    } else {
        let now = bin::now();
        let line = |entry: &bin::Entry| format!("{:>14}  {}\n", text::age(entry.deleted, now), text::path(&entry.path));
        entries.iter().map(line).collect()
    };
    (answer, true)
}

/// Writes a line for the person at the terminal. If nobody can read it, there is nobody to tell that
/// either: the exit code says how it went.
fn complain(line: &str) {
    let _ = io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// What became of one path.
pub struct Outcome {
    pub path: PathBuf,
    pub error: Option<String>,
}

fn change(request: &Request, elevation: bin::Elevation) -> (String, bool) {
    let paths: Vec<_> = request.operands.iter().map(PathBuf::from).collect();
    let (done, outcomes) = match request.command {
        Command::Restore => ("restored", bin::restore(paths)),
        Command::Purge => ("deleted for good", bin::purge(paths, request.yes)),
        // Like rm, it says nothing of what went well.
        _ => ("", bin::trash(paths, request, elevation)),
    };
    let all_well = outcomes.iter().all(|outcome| outcome.error.is_none());
    if request.json {
        let answer = text::json_list(outcomes.iter().map(|outcome| match &outcome.error {
            None => format!("{}, \"done\": true", text::json_path(&outcome.path)),
            Some(error) => {
                format!("{}, \"done\": false, \"error\": {}", text::json_path(&outcome.path), text::json_string(error))
            }
        }));
        return (answer, all_well);
    }
    let mut answer = String::new();
    for outcome in &outcomes {
        let path = text::path(&outcome.path);
        match &outcome.error {
            Some(error) => complain(&format!("trash2: {path}: {error}")),
            None if done.is_empty() => {}
            None => answer.push_str(&format!("{done}: {path}\n")),
        }
    }
    (answer, all_well)
}
