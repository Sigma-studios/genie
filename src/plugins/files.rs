//! `/files name`: every file by name, through the répertoire daemon, which answers
//! in milliseconds (newline-delimited JSON, see docs/PROTOCOL.md there).
//!
//! Queries with a slash are paths. Every segment before the last slash is an
//! exact folder name and only the last one matches loosely, so `genie/s` lists
//! what's in folders named genie that matches "s". The first folder is found
//! by a search, the rest by listing one level at a time. A query starting with
//! / or ~ is a real path and is listed from the filesystem. Tab on a folder
//! completes it with a slash, to go one level down.
//!
//! The regular search also lists files, after apps. For a plain name of three
//! letters or more, the first four come before the web search and the rest
//! after it; for a path, which is plainly what's wanted, all of them come
//! before. Tab there stays in the regular search.

use crate::config;
use crate::launch;
use crate::plugins::apps::Openers;
use crate::plugin::AFTER_WEB;
use crate::plugin::Action;
use crate::plugin::Command;
use crate::plugin::Effect;
use crate::plugin::Icon;
use crate::plugin::Item;
use crate::plugin::Plugin;
use crate::plugin::Preview;
use crate::plugin::Query;
use base64::Engine;
use serde_json::Value;
use serde_json::json;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// The list says how many more there are and grows when asked, so a broad
/// query like `.png` gets plenty to go through. Past this, a last row says
/// how many more match and opens them all in Fractale. Measured on 1.3M
/// names: a search takes 85-165 ms whatever the limit (the scan over every
/// name is most of it); 1000 results add about 3 ms and 190 KiB over 200,
/// 10 000 add 35 ms and 1.7 MiB, more rows than anyone scrolls.
const LIMIT: usize = 1000;
/// Folders followed per path segment. Only exact names are followed, so this
/// only bites on common names (`src/`, `target/`).
const ANCHORS: usize = 20;
/// Entries asked for per listed folder.
const LISTING: usize = 5000;
/// Fewer letters than this match too much to be worth listing in the regular
/// search.
const REGULAR_MINIMUM: usize = 3;
/// Few enough there that the web search, after them, stays within reach. The
/// rest come after it.
const REGULAR_LIMIT: usize = 4;
/// Below apps.
const TIER: u8 = 1;

pub struct Files {
    /// What else opens a file, for Open with.
    openers: Openers,
    terminal: Vec<String>,
}

impl Files {
    pub fn new(openers: Openers, terminal: Vec<String>) -> Self {
        Self { openers, terminal }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Hit {
    path: String,
    kind: String,
    bytes: Option<u64>,
    rank: Rank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Exact,
    /// Ends the name, at a word start: `.blend` in `scene.blend`.
    Suffix,
    Prefix,
    Word,
    Substring,
}

impl Rank {
    fn parse(name: &str) -> Self {
        match name {
            "exact" => Self::Exact,
            "suffix" => Self::Suffix,
            "prefix" => Self::Prefix,
            "word" => Self::Word,
            _ => Self::Substring,
        }
    }

    fn score(self) -> f32 {
        match self {
            Self::Exact => 1.0,
            Self::Suffix => 0.9,
            Self::Prefix => 0.8,
            Self::Word => 0.6,
            Self::Substring => 0.4,
        }
    }
}

struct Daemon {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Daemon {
    fn connect(timeout: Duration) -> Result<Self, String> {
        let socket = std::env::var("REPERTOIRE_SOCKET").unwrap_or_else(|_| "/run/repertoire/repertoire.sock".into());
        let writer = UnixStream::connect(socket).map_err(|e| format!("répertoire isn't running ({e})"))?;
        writer.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        writer.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let reader = BufReader::new(writer.try_clone().map_err(|e| e.to_string())?);
        Ok(Self { writer, reader })
    }

    fn request(&mut self, mut message: Value) -> Result<Value, String> {
        message["v"] = json!(1);
        let mut line = message.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).map_err(|e| format!("répertoire isn't answering ({e})"))?;
        let mut answer = String::new();
        self.reader.read_line(&mut answer).map_err(|e| format!("répertoire isn't answering ({e})"))?;
        let answer: Value = serde_json::from_str(&answer).map_err(|_| "unexpected answer from répertoire".to_string())?;
        if answer["type"] == "Error" {
            return Err(answer["message"].as_str().unwrap_or("error").to_string());
        }
        Ok(answer)
    }

    /// (path, kind, bytes) of what's in a folder.
    fn children(&mut self, folder: &str, files: bool) -> Result<Vec<(String, String, Option<u64>)>, String> {
        let answer = self.request(json!({
            "type": "Children", "path": folder, "files": files, "sort": "size", "limit": LISTING,
        }))?;
        let join = |name: String| format!("{}/{}", folder.trim_end_matches('/'), name);
        let mut out: Vec<_> = list(&answer["dirs"])
            .iter()
            .map(|d| (join(wire_path(d, "name")), "dir".to_string(), d["total"].as_u64()))
            .collect();
        out.extend(list(&answer["files"]).iter().map(|f| {
            (join(wire_path(f, "name")), f["kind"].as_str().unwrap_or("file").to_string(), f["bytes"].as_u64())
        }));
        Ok(out)
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Paths are plain strings, or base64 bytes when not valid UTF-8. Those get
/// lossy text here: they display, though they won't open.
fn wire_path(object: &Value, field: &str) -> String {
    if let Some(text) = object[field].as_str() {
        return text.to_string();
    }
    let encoded = object[format!("{field}_b64")].as_str().unwrap_or("");
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap_or_default();
    std::ffi::OsString::from_vec(bytes).to_string_lossy().into_owned()
}

fn word_start(name: &str, at: usize) -> bool {
    let Some(a) = name[..at].chars().next_back() else { return true };
    let Some(b) = name[at..].chars().next() else { return false };
    (a.is_ascii() && !a.is_alphanumeric()) || (a.is_lowercase() && b.is_uppercase()) || (a.is_alphabetic() && b.is_numeric())
}

/// How `query` matches `name`, like the daemon's Search ranks it.
fn rank(name: &str, query: &str) -> Option<Rank> {
    let (lower, query) = (name.to_lowercase(), query.to_lowercase());
    if query.is_empty() {
        return Some(Rank::Prefix);
    }
    // A pattern for the whole name, `*.blend`: every match is as good.
    if query.contains(['*', '?']) {
        let (name, pattern): (Vec<char>, Vec<char>) = (lower.chars().collect(), query.chars().collect());
        return glob(&name, &pattern).then_some(Rank::Exact);
    }
    // Lowercasing can change lengths; word starts are only checked if it didn't.
    let same_layout = lower.len() == name.len();
    if let Some(end) = lower.len().checked_sub(query.len()).filter(|&end| end > 0 && lower.ends_with(&query))
        && same_layout
        && name.is_char_boundary(end)
        && (word_start(name, end) || query.starts_with(|c: char| !c.is_alphanumeric()))
    {
        return Some(Rank::Suffix);
    }
    let mut best = None;
    for (at, _) in lower.match_indices(&query) {
        if at == 0 {
            return Some(if query.len() == lower.len() { Rank::Exact } else { Rank::Prefix });
        }
        if same_layout && name.is_char_boundary(at) && word_start(name, at) {
            return Some(Rank::Word);
        }
        best = Some(Rank::Substring);
    }
    best
}

/// `*` any run of characters, `?` any one, the rest as is. Greedy with one
/// backtrack point, as répertoire matches.
fn glob(name: &[char], pattern: &[char]) -> bool {
    let (mut n, mut p) = (0, 0);
    let mut back: Option<(usize, usize)> = None;
    while n < name.len() {
        if pattern.get(p) == Some(&'*') {
            back = Some((p, n));
            p += 1;
        } else if pattern.get(p).is_some_and(|&c| c == '?' || c == name[n]) {
            n += 1;
            p += 1;
        } else if let Some((bp, bn)) = back {
            p = bp + 1;
            n = bn + 1;
            back = Some((bp, bn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Daemon order: rank, then shorter names, then larger sizes. With nothing
/// after the slash it's a listing, so just largest first.
fn best_first(hits: &mut [Hit], query: &str) {
    if query.is_empty() {
        hits.sort_by_key(|h| std::cmp::Reverse(h.bytes.unwrap_or(0)));
    } else {
        hits.sort_by_key(|h| (h.rank, base_name(&h.path).len(), std::cmp::Reverse(h.bytes.unwrap_or(0))));
    }
}

fn base_name(path: &str) -> &str {
    Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path)
}

/// The best matches, and how many there are in all (as many as were sent,
/// from a répertoire too old to count).
fn search(query: &str) -> Result<(Vec<Hit>, usize), String> {
    let mut daemon = Daemon::connect(Duration::from_secs(2))?;
    let answer = daemon.request(json!({"type": "Search", "query": query, "limit": LIMIT}))?;
    let hits: Vec<Hit> = list(&answer["results"])
        .iter()
        .map(|r| Hit {
            path: wire_path(r, "path"),
            kind: r["kind"].as_str().unwrap_or("file").to_string(),
            bytes: r["bytes"].as_u64(),
            rank: Rank::parse(r["rank"].as_str().unwrap_or("")),
        })
        .collect();
    let total = (answer["total"].as_u64().unwrap_or(0) as usize).max(hits.len());
    Ok((hits, total))
}

/// The last row when there are more matches than were listed: Enter shows
/// them all in Fractale's search.
fn more_item(query: &str, listed: usize, total: usize) -> Option<Item> {
    let more = total.checked_sub(listed).filter(|&n| n > 0)?;
    let argv = ["fractale", "--search", query].map(String::from).to_vec();
    let item = Item::new("files.more", format!("{} more", thousands(more)), "Show them all in Fractale", Icon::Theme("system-search".into()))
        .action(Action::new("open", "Show them all in Fractale", Effect::Spawn { argv, cwd: None, id: "fractale".into() }));
    // Below every file.
    Some(item.score(-10.0))
}

/// 12345 → "12 345", as French writes it.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

/// `a/b/c`: folders named a (anywhere), then b directly inside, then whatever
/// in those matches c.
fn search_path(query: &str) -> Result<Vec<Hit>, String> {
    let (folders, last) = query.rsplit_once('/').unwrap_or(("", query));
    let mut folders = folders.split('/').filter(|f| !f.is_empty());
    let Some(first) = folders.next() else { return Ok(Vec::new()) };
    let mut daemon = Daemon::connect(Duration::from_secs(2))?;
    let answer = daemon.request(json!({"type": "Search", "query": first, "limit": ANCHORS, "kinds": ["dir"]}))?;
    let mut found: Vec<String> = list(&answer["results"])
        .iter()
        .filter(|r| r["rank"] == "exact")
        .map(|r| wire_path(r, "path"))
        .collect();
    for name in folders {
        let name = name.to_lowercase();
        let mut next = Vec::new();
        for folder in &found {
            next.extend(
                daemon.children(folder, false)?.into_iter().map(|c| c.0).filter(|p| base_name(p).to_lowercase() == name),
            );
        }
        next.truncate(ANCHORS);
        found = next;
    }
    let mut hits = Vec::new();
    for folder in &found {
        for (path, kind, bytes) in daemon.children(folder, true)? {
            if let Some(rank) = rank(base_name(&path), last) {
                hits.push(Hit { path, kind, bytes, rank });
            }
        }
    }
    best_first(&mut hits, last);
    hits.truncate(LIMIT);
    Ok(hits)
}

fn expand_home(path: &str) -> String {
    match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{}{rest}", config::home().display()),
        _ => path.to_string(),
    }
}

/// `/x/y/z` or `~/y/z`: what's in /x/y (or ~/y) matching z, from the
/// filesystem. Folder totals come from the daemon when it runs.
fn list_real(query: &str) -> Vec<Hit> {
    let (base, last) = query.rsplit_once('/').unwrap_or((query, ""));
    let folder = expand_home(if base.is_empty() { "/" } else { base });
    let Ok(entries) = std::fs::read_dir(&folder) else { return Vec::new() };
    let totals: std::collections::HashMap<String, Option<u64>> = Daemon::connect(Duration::from_millis(500))
        .and_then(|mut d| d.children(&folder, false))
        .map(|children| children.into_iter().map(|(p, _, b)| (p, b)).collect())
        .unwrap_or_default();
    let mut hits = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rank) = name.to_str().and_then(|n| rank(n, last)) else { continue };
        let path = entry.path().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else { continue };
        let (kind, bytes) = if kind.is_dir() {
            ("dir", totals.get(&path).copied().flatten())
        } else {
            use std::os::unix::fs::MetadataExt;
            // Allocated, as the daemon counts.
            let bytes = entry.metadata().ok().map(|m| m.blocks() * 512);
            (if kind.is_symlink() { "symlink" } else { "file" }, bytes)
        };
        hits.push(Hit { path, kind: kind.to_string(), bytes, rank });
    }
    best_first(&mut hits, last);
    hits.truncate(LIMIT);
    hits
}

/// `folder/name`, `~/path` or `/home/path`. A leading slash is otherwise a
/// command (plugin.rs), so `/files /` is how to list the root itself.
fn is_path(text: &str) -> bool {
    text.contains('/') || text.starts_with('~')
}

fn human(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if n < 1024.0 {
            return format!("{n:.0} {unit}");
        }
        n /= 1024.0;
    }
    format!("{n:.0} TiB")
}

fn file_icon(path: &str, kind: &str) -> Icon {
    if kind == "dir" {
        return Icon::Theme("folder".into());
    }
    let name = mime_guess::from_path(path).first().map_or_else(
        || "text-x-generic".to_string(),
        |mime| format!("{}-{}", mime.type_(), mime.subtype()),
    );
    Icon::Theme(name)
}

/// What the preview is made from, read here, off the UI thread. Folders
/// have none.
fn preview(path: &str) -> Option<Preview> {
    let metadata = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some(Preview { path: path.into(), mtime: metadata.mtime(), size: metadata.len() })
}

impl Files {
    /// A plain name in the regular search: a few files above the web search,
    /// and the rest below it.
    fn regular_items(&self, hits: Vec<Hit>, more: Option<Item>) -> Vec<Item> {
        hits.into_iter()
            .enumerate()
            .map(|(i, hit)| self.item(hit, "", "", i).tier(if i < REGULAR_LIMIT { TIER } else { AFTER_WEB }))
            .chain(more.map(|m| m.tier(AFTER_WEB)))
            .collect()
    }

    /// `command` is what Tab keeps in front of the path, like `/files `.
    /// Enter opens it, Alt its folder (a folder's own terminal); the rest are
    /// in the list Alt+Down shows.
    fn item(&self, hit: Hit, command: &str, typed: &str, position: usize) -> Item {
        let dir = hit.kind == "dir";
        let name = base_name(&hit.path).to_string();
        let parent = Path::new(&hit.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let subtitle = hit.bytes.map_or_else(|| parent.clone(), |b| format!("{} · {parent}", human(b)));
        let slash = if dir { "/" } else { "" };
        let mut item = Item::new(&hit.path, format!("{name}{slash}"), subtitle, file_icon(&hit.path, &hit.kind))
            .action(Action::new("open", "Open", Effect::Open(hit.path.clone())));
        if !dir {
            item = item
                .action(Action::new("folder", "Open the containing folder", Effect::Open(parent.clone())))
                .preview(preview(&hit.path));
        }
        // A file's own path is typed in, for a command to go before it.
        let (there, prefill) = if dir { (hit.path.clone(), None) } else { (parent, Some(hit.path.as_str())) };
        let shell = Effect::Spawn {
            argv: launch::terminal_in(&self.terminal, &there, prefill),
            cwd: Some(there.into()),
            id: "genie-terminal".into(),
        };
        item = item
            .action(Action::new("terminal", "Open a terminal there", shell))
            .action(Action::new("copy-file", if dir { "Copy the folder" } else { "Copy the file" }, Effect::CopyFile(hit.path.clone().into())))
            .action(Action::new("copy", "Copy the path", Effect::Copy(hit.path.clone())));
        for opener in self.openers.of(&hit.path, dir) {
            let open = Effect::Spawn { argv: opener.argv, cwd: opener.cwd, id: opener.id.clone() };
            item = item.action(Action::new(&format!("open-with:{}", opener.id), &format!("Open with {}", opener.name), open));
        }
        // The score keeps the daemon's order among results of the same rank.
        item.completion(format!("{command}{typed}{name}{slash}")).score(hit.rank.score() - position as f32 * 0.001)
    }
}

impl Plugin for Files {
    fn id(&self) -> &'static str {
        "files"
    }

    fn group(&self) -> &'static str {
        "Files"
    }

    fn commands(&self) -> Vec<Command> {
        vec![Command::new("files", &["f"], "Find files and folders by name, or by path", "folder")]
    }

    fn regular(&self) -> bool {
        true
    }

    fn query(&self, query: &Query) {
        let text = query.text.trim();
        let regular = query.command.is_none();
        if regular && !is_path(text) {
            if text.chars().count() < REGULAR_MINIMUM {
                return;
            }
            // Nothing to say if the daemon's down: this wasn't asked for.
            if let Ok((hits, total)) = search(text) {
                let more = more_item(text, hits.len(), total);
                query.send(self.regular_items(hits, more));
            }
            return;
        }
        let typed = text.rsplit_once('/').map_or(String::new(), |(base, _)| format!("{base}/"));
        // Only a name search is counted past what it lists.
        let mut more = None;
        let hits = if text.starts_with(['/', '~']) {
            Ok(list_real(text))
        } else if text.contains('/') {
            search_path(text)
        } else if text.chars().count() >= 2 {
            search(text).map(|(hits, total)| {
                more = more_item(text, hits.len(), total);
                hits
            })
        } else {
            return;
        };
        match hits {
            Ok(hits) if regular => query.send(hits.into_iter().enumerate().map(|(i, h)| self.item(h, "", &typed, i).tier(TIER)).collect()),
            Ok(hits) => query.send(hits.into_iter().enumerate().map(|(i, h)| self.item(h, "/files ", &typed, i)).chain(more).collect()),
            Err(_) if regular => {}
            Err(error) => {
                query.send(vec![Item::new("files.error", "Répertoire", error, Icon::Theme("dialog-warning".into())).score(1.0)]);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Files {
        Files::new(Openers::default(), vec!["term".into(), "--".into()])
    }

    #[test]
    fn files_and_folders_have_their_actions() {
        let file = Hit { path: "/h/a b.png".into(), kind: "file".into(), bytes: Some(3), rank: Rank::Prefix };
        let ids = |item: Item| item.actions.iter().map(|a| a.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(files().item(file.clone(), "", "", 0)), ["open", "folder", "terminal", "copy-file", "copy"]);
        let dir = Hit { kind: "dir".into(), path: "/h/d".into(), ..file.clone() };
        let item = files().item(dir, "", "", 0);
        assert_eq!(ids(item.clone()), ["open", "terminal", "copy-file", "copy"]);
        match &item.actions[1].effect {
            Effect::Spawn { cwd, argv, .. } => {
                assert_eq!(cwd.as_deref(), Some(Path::new("/h/d")), "a folder's terminal opens in it");
                assert_eq!(&argv[..2], ["term", "--"]);
                assert!(argv.iter().any(|a| a == "/h/d"), "and goes there itself");
            }
            _ => panic!("a terminal should start"),
        }
        match &files().item(file, "", "", 0).actions[2].effect {
            Effect::Spawn { cwd, .. } => assert_eq!(cwd.as_deref(), Some(Path::new("/h")), "a file's in its folder"),
            _ => panic!("a terminal should start"),
        }
    }

    #[test]
    fn ranks_like_the_daemon() {
        assert_eq!(rank("main.rs", "main.rs"), Some(Rank::Exact));
        assert_eq!(rank("main.rs", "MAIN"), Some(Rank::Prefix));
        assert_eq!(rank("my_file", "file"), Some(Rank::Suffix));
        assert_eq!(rank("my_file.txt", "file"), Some(Rank::Word));
        assert_eq!(rank("myFile", "file"), Some(Rank::Suffix));
        assert_eq!(rank("myFiles", "file"), Some(Rank::Word));
        assert_eq!(rank("Newton.blend", ".blend"), Some(Rank::Suffix));
        assert_eq!(rank(".blender", ".blend"), Some(Rank::Prefix));
        assert_eq!(rank(".config", ".conf"), Some(Rank::Prefix));
        assert_eq!(rank("nginx.conf", ".conf"), Some(Rank::Suffix));
        assert_eq!(rank("Newton.BLEND", "*.blend"), Some(Rank::Exact));
        assert_eq!(rank(".blender", "*.blend"), None);
        assert_eq!(rank("a1.rs", "a?.rs"), Some(Rank::Exact));
        assert_eq!(rank("abcbcd", "a*bcd"), Some(Rank::Exact));
        assert_eq!(rank("été.mp4", "?té*"), Some(Rank::Exact));
        assert_eq!(rank("profile", "file"), Some(Rank::Substring));
        assert_eq!(rank("main.rs", "zzz"), None);
        assert_eq!(rank("anything", ""), Some(Rank::Prefix));
    }

    #[test]
    fn non_ascii_names_dont_panic() {
        assert_eq!(rank("répertoire", "pert"), Some(Rank::Substring));
        assert_eq!(rank("İstanbul", "stan"), Some(Rank::Substring));
    }

    #[test]
    fn listings_sort_by_size_and_searches_by_rank() {
        let hit = |path: &str, bytes, rank| Hit { path: path.into(), kind: "file".into(), bytes: Some(bytes), rank };
        let mut hits = vec![hit("/a/longer", 9, Rank::Substring), hit("/a/b", 1, Rank::Prefix)];
        best_first(&mut hits, "x");
        assert_eq!(hits[0].path, "/a/b");
        best_first(&mut hits, "");
        assert_eq!(hits[0].path, "/a/longer");
    }

    #[test]
    fn sizes_and_mime_icons() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(2048), "2 KiB");
        assert_eq!(file_icon("/x/a.pdf", "file"), Icon::Theme("application-pdf".into()));
        assert_eq!(file_icon("/x/a", "dir"), Icon::Theme("folder".into()));
    }

    #[test]
    fn files_have_a_preview_and_folders_dont() {
        let dir = std::env::temp_dir().join(format!("genie-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.png");
        std::fs::write(&file, b"12345").unwrap();
        let found = preview(file.to_str().unwrap()).unwrap();
        assert_eq!((found.path, found.size), (file.clone(), 5));
        assert!(found.mtime > 0);
        assert_eq!(preview(dir.to_str().unwrap()), None);
        assert_eq!(preview("/no/such/file"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_few_files_come_before_the_web_and_the_rest_after() {
        let hit = |i: usize| Hit { path: format!("/x/{i}.png"), kind: "file".into(), bytes: None, rank: Rank::Substring };
        let items = files().regular_items((0..7).map(hit).collect(), None);
        let tiers: Vec<u8> = items.iter().map(|i| i.tier).collect();
        assert_eq!(tiers, [TIER, TIER, TIER, TIER, AFTER_WEB, AFTER_WEB, AFTER_WEB]);
        assert!(items[3].score > items[4].score, "the daemon's order stays");
    }

    #[test]
    fn more_matches_than_listed_end_the_list() {
        assert!(more_item(".png", 1000, 1000).is_none());
        let more = more_item(".png", 1000, 13_456).unwrap();
        assert_eq!(more.title, "12\u{202f}456 more");
        let hit = |i: usize| Hit { path: format!("/x/{i}.png"), kind: "file".into(), bytes: None, rank: Rank::Substring };
        let items = files().regular_items((0..1000).map(hit).collect(), Some(more));
        let last = items.last().unwrap();
        assert_eq!((last.id.as_str(), last.tier), ("files.more", AFTER_WEB));
        assert!(items.iter().all(|i| i.id == "files.more" || i.score > last.score), "below every file");
        match &last.actions[0].effect {
            Effect::Spawn { argv, .. } => assert_eq!(argv, &["fractale", "--search", ".png"]),
            _ => panic!("Enter should start Fractale"),
        }
    }

    #[test]
    fn paths_are_recognised() {
        assert!(is_path("Projects/r"));
        assert!(is_path("~/Doc"));
        assert!(!is_path("projects"));
    }

    #[test]
    fn a_path_from_the_root_lists_the_folder() {
        let dir = std::env::temp_dir().join(format!("genie-path-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("screenshots")).unwrap();
        std::fs::write(dir.join("banner.png"), b"1").unwrap();
        let (events, received) = std::sync::mpsc::channel();
        let mut runner = crate::plugin::Runner::new(vec![std::sync::Arc::new(files())], events);
        let typed = format!("{}/", dir.display());
        assert_eq!(runner.run(&typed).pending, 1, "the files plugin is asked");
        let crate::Event::Results { items, .. } = received.recv().unwrap() else { panic!("results come first") };
        let mut found: Vec<_> = items.into_iter().map(|i| (i.title, i.completion.unwrap())).collect();
        found.sort();
        let expected = ["banner.png", "screenshots/"].map(|name| (name.to_string(), format!("{typed}{name}")));
        assert_eq!(found, expected);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tab_keeps_where_it_was_typed() {
        let hit = Hit { path: "/h/Projects/rust".into(), kind: "dir".into(), bytes: None, rank: Rank::Prefix };
        assert_eq!(files().item(hit.clone(), "", "Projects/", 0).completion.as_deref(), Some("Projects/rust/"));
        assert_eq!(files().item(hit, "/files ", "Projects/", 0).completion.as_deref(), Some("/files Projects/rust/"));
    }

    #[test]
    fn wire_paths_can_be_bytes() {
        assert_eq!(wire_path(&json!({"path": "/a"}), "path"), "/a");
        assert_eq!(wire_path(&json!({"path_b64": "L2E="}), "path"), "/a");
    }
}
