//! Files on the clipboard, which smithay-clipboard can't do: it only offers
//! text. A file goes there the way file managers put it, so pasting into one,
//! or into a chat, gives the file; an image is also its picture, for what takes
//! pictures, and a text file its text, for an editor.
//!
//! wayapp doesn't speak the data device protocol to us, so this gets its own
//! event queue on the same connection, as activation.rs does, and its own
//! thread: a paste can come at any time after the launcher has hidden, and the
//! daemon answers it for as long as the file stays the clipboard's. Setting
//! the selection takes a serial from our input, so this listens to the
//! keyboard and pointer too.

use percent_encoding::AsciiSet;
use percent_encoding::NON_ALPHANUMERIC;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use wayland_client::Connection;
use wayland_client::Dispatch;
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_data_device;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::WlDataOffer;
use wayland_client::protocol::wl_data_source;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_keyboard;
use wayland_client::protocol::wl_keyboard::WlKeyboard;
use wayland_client::protocol::wl_pointer;
use wayland_client::protocol::wl_pointer::WlPointer;
use wayland_client::protocol::wl_registry;
use wayland_client::protocol::wl_seat;
use wayland_client::protocol::wl_seat::WlSeat;

/// Bigger than this, a text file isn't copied as text: nobody pastes that much.
const TEXT_LIMIT: u64 = 4 << 20;

/// Kept whole in a file URI: what isn't a letter or a digit is escaped, but
/// for these.
const URI_KEPT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'/').remove(b'-').remove(b'_').remove(b'.').remove(b'~');

const TEXT: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];

/// The file on the clipboard now, and how it's offered.
struct Copied {
    source: WlDataSource,
    path: PathBuf,
}

/// What `copy` needs, from the thread that answers pastes.
#[derive(Default)]
struct Shared {
    manager: Option<WlDataDeviceManager>,
    seat: Option<WlSeat>,
    device: Option<WlDataDevice>,
    /// From the latest input on our surface.
    serial: Option<u32>,
    copied: Option<Copied>,
}

/// The thread's.
#[derive(Default)]
struct State {
    shared: Arc<Mutex<Shared>>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    /// What someone else put on the clipboard, dropped when it changes.
    offer: Option<WlDataOffer>,
}

pub struct FileClipboard {
    conn: Connection,
    queue: QueueHandle<State>,
    shared: Arc<Mutex<Shared>>,
}

impl FileClipboard {
    pub fn new(conn: &Connection) -> Self {
        let mut queue = conn.new_event_queue();
        let mut state = State::default();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        // The globals, then the seat's keyboard and pointer.
        for _ in 0..2 {
            if let Err(e) = queue.roundtrip(&mut state) {
                log::warn!("no copying files: {e}");
            }
        }
        let handle = queue.handle();
        let shared = state.shared.clone();
        {
            let mut shared = shared.lock().unwrap();
            if let (Some(manager), Some(seat)) = (&shared.manager, &shared.seat) {
                shared.device = Some(manager.get_data_device(seat, &handle, ()));
            } else {
                log::warn!("no copying files: the compositor has no data device");
            }
        }
        std::thread::spawn(move || {
            // wayapp's thread reads the connection too: whichever reads hands
            // the other its events.
            loop {
                if let Err(e) = queue.blocking_dispatch(&mut state) {
                    log::warn!("copying files stopped: {e}");
                    return;
                }
            }
        });
        Self { conn: conn.clone(), queue: handle, shared }
    }

    pub fn copy(&self, path: &Path) {
        let mut state = self.shared.lock().unwrap();
        let (Some(manager), Some(device)) = (&state.manager, &state.device) else { return };
        let Some(serial) = state.serial else {
            log::warn!("can't copy {}: no input to copy it with", path.display());
            return;
        };
        let source = manager.create_data_source(&self.queue, ());
        for mime in offers(path) {
            source.offer(mime.to_string());
        }
        device.set_selection(Some(&source), serial);
        if let Some(old) = state.copied.replace(Copied { source, path: path.to_path_buf() }) {
            old.source.destroy();
        }
        drop(state);
        let _ = self.conn.flush();
    }
}

/// What a file is offered as. The file itself first, as file managers offer
/// it, then its picture or its text. Its path, as text, when it has neither:
/// what a terminal pastes.
fn offers(path: &Path) -> Vec<&'static str> {
    let mut offers = vec!["text/uri-list", "x-special/gnome-copied-files"];
    match kind(path) {
        Kind::Image(mime) => {
            offers.push(mime);
            if mime != "image/png" && decodable(mime) {
                offers.push("image/png");
            }
        }
        Kind::Text | Kind::Other => offers.extend(TEXT),
    }
    offers
}

enum Kind {
    Image(&'static str),
    Text,
    Other,
}

fn kind(path: &Path) -> Kind {
    let Some(mime) = mime_guess::from_path(path).first() else { return Kind::Other };
    if mime.type_() == "image" {
        let essence = mime.essence_str();
        return IMAGES.iter().find(|i| **i == essence).map_or(Kind::Other, |i| Kind::Image(i));
    }
    if is_text(mime.type_().as_str(), mime.subtype().as_str())
        && std::fs::metadata(path).is_ok_and(|m| m.len() <= TEXT_LIMIT)
    {
        return Kind::Text;
    }
    Kind::Other
}

/// The pictures pasted as pictures.
const IMAGES: [&str; 7] = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp", "image/svg+xml", "image/avif"];

/// What the image crate here can turn into a PNG, for what only takes those.
fn decodable(mime: &str) -> bool {
    mime == "image/jpeg"
}

/// Text, and the application types that are text too: code and configuration.
pub fn is_text(type_: &str, subtype: &str) -> bool {
    type_ == "text"
        || matches!(
            subtype,
            "json" | "xml" | "javascript" | "x-javascript" | "toml" | "x-toml" | "yaml" | "x-yaml" | "x-sh" | "x-shellscript"
                | "sql" | "x-httpd-php" | "x-python" | "x-perl" | "x-ruby" | "x-tex" | "x-latex" | "rtf"
        )
}

pub fn file_uri(path: &Path) -> String {
    format!("file://{}", percent_encoding::percent_encode(path.as_os_str().as_bytes(), URI_KEPT))
}

/// What a paste of this type gets.
fn contents(path: &Path, mime: &str) -> std::io::Result<Vec<u8>> {
    Ok(match mime {
        "text/uri-list" => format!("{}\r\n", file_uri(path)).into_bytes(),
        "x-special/gnome-copied-files" => format!("copy\n{}", file_uri(path)).into_bytes(),
        _ if TEXT.contains(&mime) => match kind(path) {
            Kind::Text => String::from_utf8_lossy(&std::fs::read(path)?).into_owned().into_bytes(),
            _ => path.as_os_str().as_bytes().to_vec(),
        },
        "image/png" if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) => {
            let image = image::open(path).map_err(std::io::Error::other)?;
            let mut png = Vec::new();
            image.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(std::io::Error::other)?;
            png
        }
        _ => std::fs::read(path)?,
    })
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global { name, interface, version } = event else { return };
        let mut shared = state.shared.lock().unwrap();
        match interface.as_str() {
            "wl_data_device_manager" => shared.manager = Some(registry.bind(name, version.min(3), queue, ())),
            "wl_seat" if shared.seat.is_none() => shared.seat = Some(registry.bind(name, version.min(5), queue, ())),
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(state: &mut Self, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, queue: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: wayland_client::WEnum::Value(capabilities) } = event {
            if capabilities.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(queue, ()));
            }
            if capabilities.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(queue, ()));
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => {
                state.shared.lock().unwrap().serial = Some(serial);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(state: &mut Self, _: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { serial, .. } = event {
            state.shared.lock().unwrap().serial = Some(serial);
        }
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(state: &mut Self, _: &WlDataDevice, event: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        // Offers are made for every selection and drag: ours is only to drop.
        match event {
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut state.offer, id) {
                    old.destroy();
                }
            }
            wl_data_device::Event::Enter { id: Some(offer), .. } => offer.destroy(),
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(_: &mut Self, _: &WlDataOffer, _: <WlDataOffer as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataSource, ()> for State {
    fn event(state: &mut Self, source: &WlDataSource, event: wl_data_source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let shared = state.shared.lock().unwrap();
                let Some(copied) = shared.copied.as_ref().filter(|c| c.source == *source) else { return };
                let path = copied.path.clone();
                drop(shared);
                // Off this thread: a big file, or a slow reader, would hold up
                // the next paste.
                std::thread::spawn(move || {
                    let written = contents(&path, &mime_type).and_then(|bytes| std::fs::File::from(fd).write_all(&bytes));
                    if let Err(e) = written {
                        log::warn!("couldn't paste {} as {mime_type}: {e}", path.display());
                    }
                });
            }
            wl_data_source::Event::Cancelled => {
                let mut shared = state.shared.lock().unwrap();
                if shared.copied.as_ref().is_some_and(|c| c.source == *source) {
                    shared.copied = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_offered_as_files_then_pictures_or_text() {
        let dir = std::env::temp_dir().join(format!("genie-clipboard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let notes = dir.join("notes é.md");
        std::fs::write(&notes, "# hi\n").unwrap();
        let offers_of = |name: &str| offers(&dir.join(name));
        assert_eq!(offers_of("a.png")[2..], ["image/png"]);
        assert_eq!(offers_of("a.jpg")[2..], ["image/jpeg", "image/png"]);
        assert!(offers(&notes).contains(&"text/plain"));
        assert!(offers_of("a.pdf").contains(&"UTF8_STRING"), "a terminal pastes its path");
        assert_eq!(offers_of("a.pdf")[..2], ["text/uri-list", "x-special/gnome-copied-files"]);

        let uri = format!("file://{}/notes%20%C3%A9.md", dir.display());
        assert_eq!(contents(&notes, "text/uri-list").unwrap(), format!("{uri}\r\n").into_bytes());
        assert_eq!(contents(&notes, "x-special/gnome-copied-files").unwrap(), format!("copy\n{uri}").into_bytes());
        assert_eq!(contents(&notes, "text/plain").unwrap(), b"# hi\n");
        assert_eq!(contents(&dir.join("a.pdf"), "UTF8_STRING").unwrap(), dir.join("a.pdf").as_os_str().as_bytes());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
