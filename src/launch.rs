//! Starting things. Each program gets its own app-<id>-<rand>.scope, the XDG
//! convention Plasma follows, or task managers file it under the launcher.
//!
//! An app's new window can also be placed: launch.toml (config.rs) gives a
//! command to go before the app's own, inside its scope, for each place. Génie
//! knows nothing of how: on niri it's niri-place, elsewhere nothing.

use crate::config;
use std::path::Path;
use std::process::Command;
use std::process::Stdio;

pub fn spawn(argv: &[String], cwd: Option<&Path>, id: &str, token: Option<&str>) {
    let Some(program) = argv.first() else { return };
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--scope", "--quiet", "--collect", "--slice=app.slice"])
        .arg(format!("--unit=app-{}-{:08x}", escape_unit(id), random()))
        .arg("--")
        .arg(program)
        .args(&argv[1..]);
    run(command, cwd, token);
}

/// Where an app's new window goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// A screen of its own, the others left as they are.
    Screen,
    /// Beside the window in front, sharing its screen.
    Beside,
}

/// The app's command, with what launch.toml puts before it for this place.
pub fn placed(place: Place, argv: &[String]) -> Vec<String> {
    let launch = config::load_launch();
    let prefix = match place {
        Place::Screen => &launch.screen,
        Place::Beside => &launch.beside,
    };
    prefixed(prefix, argv, on_path)
}

/// What moves an app's open window beside the one in front, or starts it
/// there (launch.toml's bring), with the window's names and the app's
/// command. `None` without one: then Génie brings the window forward itself.
pub fn bring(names: &[String], argv: &[String]) -> Option<Vec<String>> {
    brought(&config::load_launch().bring, names, argv, on_path)
}

/// What brings an app's open window to the screen in front (launch.toml's
/// front), given what bring is. `None` without one: then Génie brings the
/// window forward where it is.
pub fn front(names: &[String], argv: &[String]) -> Option<Vec<String>> {
    brought(&config::load_launch().front, names, argv, on_path)
}

fn brought(prefix: &[String], names: &[String], argv: &[String], exists: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let program = prefix.first()?;
    if !exists(program) {
        log::warn!("{program} isn't on PATH: bringing {names:?} forward where it is");
        return None;
    }
    Some(prefix.iter().cloned().chain([names.join(","), "--".into()]).chain(argv.iter().cloned()).collect())
}

/// A prefix whose program isn't there would start nothing at all: then the
/// app starts as it is, unplaced.
fn prefixed(prefix: &[String], argv: &[String], exists: impl Fn(&str) -> bool) -> Vec<String> {
    match prefix.first() {
        Some(program) if !exists(program) => {
            log::warn!("{program} isn't on PATH: starting {argv:?} where it falls");
            argv.to_vec()
        }
        _ => prefix.iter().chain(argv).cloned().collect(),
    }
}

pub fn open(target: &str, token: Option<&str>) {
    let mut command = Command::new("xdg-open");
    command.arg(target);
    run(command, None, token);
}

fn run(mut command: Command, cwd: Option<&Path>, token: Option<&str>) {
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    // The token lets the program take focus. LD_LIBRARY_PATH is ours, from the
    // Nix wrapper that finds Vulkan: it isn't for the programs we start.
    command.env_remove("LD_LIBRARY_PATH").env_remove("XDG_ACTIVATION_TOKEN").env_remove("DESKTOP_STARTUP_ID");
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", token).env("DESKTOP_STARTUP_ID", token);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        // The scope execs into the program, so this waits for as long as it runs.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => log::warn!("couldn't start {:?}: {e}", command.get_program()),
    }
}

/// What systemd accepts in a unit name, the rest as \xNN like systemd-escape.
fn escape_unit(id: &str) -> String {
    let mut out = String::new();
    for byte in id.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b':' | b'_' | b'.' => out.push(byte as char),
            b'/' | b'-' => out.push('_'),
            _ => out.push_str(&format!("_{byte:02x}")),
        }
    }
    if out.is_empty() { "app".into() } else { out }
}

fn random() -> u32 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(std::process::id()) as u32
}

/// For what happens after the launcher has hidden.
pub fn notify(message: &str) {
    let mut command = Command::new("notify-send");
    command.args(["--app-name=Génie", "Génie", message]);
    run(command, None, None);
}

/// A terminal with a shell in this folder. The shell goes there itself: a
/// terminal that hands the window to one already running, like `wezterm
/// start`, starts it where that one is. With `typed`, fish's first prompt has
/// it written, quoted, the cursor before it, for a command to go in front;
/// another shell just opens there.
pub fn terminal_in(terminal: &[String], dir: &str, typed: Option<&str>) -> Vec<String> {
    let shell = shell();
    let fish = shell.rsplit('/').next() == Some("fish");
    let in_dir: Vec<String> = match typed {
        Some(typed) if fish => ["sh", "-c", r#"cd -- "$1" && GENIE_TYPED="$3" exec "$2" -C "$4""#, "sh", dir, &shell, typed, PREFILL]
            .map(String::from)
            .to_vec(),
        _ => ["sh", "-c", r#"cd -- "$1" && exec "$2""#, "sh", dir, &shell].map(String::from).to_vec(),
    };
    terminal.iter().cloned().chain(in_dir).collect()
}

/// fish's init command for `typed`: once, at the first prompt, which is when
/// the command line can be written.
const PREFILL: &str = "function __genie_typed --on-event fish_prompt
    functions -e __genie_typed
    commandline -r -- (string escape -- $GENIE_TYPED)
    commandline -C 0
    set -e GENIE_TYPED
end";

/// The shell a terminal opens with: fish when it's there, or else the login
/// shell.
fn shell() -> String {
    if on_path("fish") {
        return "fish".into();
    }
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "sh".into())
}

/// The first of these programs on PATH.
pub fn which(names: &[&str]) -> Option<String> {
    names.iter().find(|name| on_path(name)).map(|name| name.to_string())
}

pub fn on_path(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).exists();
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).exists()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_goes_first_when_its_program_is_there() {
        let argv = ["vivaldi".to_string(), "--new-window".to_string()];
        let prefix = ["niri-place", "beside", "--"].map(String::from);
        assert_eq!(prefixed(&prefix, &argv, |_| true), ["niri-place", "beside", "--", "vivaldi", "--new-window"]);
        assert_eq!(prefixed(&prefix, &argv, |_| false), argv);
        assert_eq!(prefixed(&[], &argv, |_| false), argv);
    }
    #[test]
    fn bring_gets_the_names_then_the_command() {
        let argv = ["vivaldi".to_string()];
        let names = ["vivaldi-stable".to_string(), "Vivaldi".to_string()];
        let prefix = ["niri-place", "bring"].map(String::from);
        assert_eq!(brought(&prefix, &names, &argv, |_| true).unwrap(), ["niri-place", "bring", "vivaldi-stable,Vivaldi", "--", "vivaldi"]);
        assert_eq!(brought(&prefix, &names, &argv, |_| false), None);
        assert_eq!(brought(&[], &names, &argv, |_| true), None);
    }


    #[test]
    fn a_terminal_goes_to_its_folder_itself() {
        let argv = terminal_in(&["wezterm".into(), "start".into(), "--".into()], "/a b", None);
        assert_eq!(argv[..7], ["wezterm", "start", "--", "sh", "-c", r#"cd -- "$1" && exec "$2""#, "sh"]);
        assert_eq!(argv[7], "/a b");
        assert_eq!(argv.len(), 9);
    }

    #[test]
    fn fish_starts_with_the_file_typed() {
        // Only where fish is the shell.
        if shell() != "fish" {
            return;
        }
        let argv = terminal_in(&[], "/a b", Some("/a b/c'd.txt"));
        assert_eq!(argv[..2], ["sh", "-c"]);
        assert_eq!(argv[3..], ["sh", "/a b", "fish", "/a b/c'd.txt", PREFILL]);
    }

    #[test]
    fn unit_names_stay_valid() {
        assert_eq!(escape_unit("org.kde.dolphin"), "org.kde.dolphin");
        assert_eq!(escape_unit("com/foo bar"), "com_foo_20bar");
        assert_eq!(escape_unit(""), "app");
    }
}
