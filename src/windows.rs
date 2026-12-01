//! The windows that are open, to bring one forward rather than start a second
//! copy of an app. KWin lists them with its Plasma protocol, COSMIC with the
//! foreign toplevel list plus its own info and management protocols. Its own
//! event queue, like activation.rs: wayapp doesn't speak these.

use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1;
use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1;
use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_info_v1;
use cosmic_protocols::toplevel_info::v1::client::zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1;
use cosmic_protocols::toplevel_management::v1::client::zcosmic_toplevel_manager_v1;
use cosmic_protocols::toplevel_management::v1::client::zcosmic_toplevel_manager_v1::ZcosmicToplevelManagerV1;
use std::collections::HashMap;
use wayland_client::Connection;
use wayland_client::Dispatch;
use wayland_client::EventQueue;
use wayland_client::Proxy;
use wayland_client::QueueHandle;
use wayland_client::backend::ObjectId;
use wayland_client::event_created_child;
use wayland_client::protocol::wl_registry;
use wayland_client::protocol::wl_seat;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1;
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window::OrgKdePlasmaWindow;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management::OrgKdePlasmaWindowManagement;

const ACTIVE: u32 = 0x1;
const MINIMIZED: u32 = 0x2;
const SKIP_TASKBAR: u32 = 0x1000;
/// zcosmic_toplevel_handle_v1's activated state.
const COSMIC_ACTIVATED: u32 = 2;

enum Window {
    Plasma(OrgKdePlasmaWindow),
    /// COSMIC's handle for the listed window, to activate it.
    Cosmic(Option<ZcosmicToplevelHandleV1>),
}

struct Open {
    window: Window,
    app_id: String,
    skip_taskbar: bool,
    /// When it was last active, to pick the most recent of an app's windows.
    last_active: u64,
}

impl Open {
    fn new(window: Window) -> Self {
        Self { window, app_id: String::new(), skip_taskbar: false, last_active: 0 }
    }
}

#[derive(Default)]
struct Cosmic {
    list: Option<ExtForeignToplevelListV1>,
    info: Option<ZcosmicToplevelInfoV1>,
    manager: Option<ZcosmicToplevelManagerV1>,
    seat: Option<WlSeat>,
}

#[derive(Default)]
struct State {
    plasma: Option<OrgKdePlasmaWindowManagement>,
    cosmic: Cosmic,
    /// By the id of the Plasma window, or of the foreign toplevel handle.
    windows: HashMap<ObjectId, Open>,
    clock: u64,
}

impl State {
    fn active(&mut self, id: &ObjectId, active: bool) {
        self.clock += 1;
        if let Some(open) = self.windows.get_mut(id)
            && active
        {
            open.last_active = self.clock;
        }
    }
}

pub struct Windows {
    queue: EventQueue<State>,
    state: State,
}

impl Windows {
    pub fn new(conn: &Connection) -> Self {
        let mut queue = conn.new_event_queue();
        let mut state = State::default();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        // The globals, the windows they list, then COSMIC's states for those.
        for _ in 0..3 {
            if let Err(e) = queue.roundtrip(&mut state) {
                log::warn!("no list of windows: {e}");
            }
        }
        let cosmic = &state.cosmic;
        let cosmic = cosmic.list.is_some() && cosmic.info.is_some() && cosmic.manager.is_some() && cosmic.seat.is_some();
        if state.plasma.is_none() && !cosmic {
            log::warn!("the compositor doesn't list windows: apps always start anew");
        }
        Self { queue, state }
    }

    /// Brings forward the latest window of the app with one of these names.
    /// `false` if it has none, or if we can't tell: then it should just start.
    pub fn focus(&mut self, names: &[String]) -> bool {
        // wayapp's thread reads the connection: this just handles what it read.
        let _ = self.queue.dispatch_pending(&mut self.state);
        let found = self
            .state
            .windows
            .values()
            .filter(|open| !open.skip_taskbar && matches(&open.app_id, names))
            .max_by_key(|open| open.last_active);
        let Some(open) = found else {
            log::debug!("no window for {names:?}");
            return false;
        };
        log::debug!("focusing {}", open.app_id);
        match &open.window {
            Window::Plasma(window) => window.set_state(ACTIVE | MINIMIZED, ACTIVE),
            Window::Cosmic(handle) => {
                let cosmic = &self.state.cosmic;
                let (Some(handle), Some(manager), Some(seat)) = (handle, &cosmic.manager, &cosmic.seat) else {
                    return false;
                };
                manager.activate(handle, seat);
            }
        }
        true
    }
}

fn matches(app_id: &str, names: &[String]) -> bool {
    !app_id.is_empty() && names.iter().any(|name| name.eq_ignore_ascii_case(app_id))
}

/// The states of a COSMIC window, an array of native-endian u32.
fn cosmic_states(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes.as_chunks::<4>().0.iter().map(|b| u32::from_ne_bytes(*b))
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
        let cosmic = &mut state.cosmic;
        match interface.as_str() {
            i if i == OrgKdePlasmaWindowManagement::interface().name => {
                let version = version.min(OrgKdePlasmaWindowManagement::interface().version);
                state.plasma = Some(registry.bind(name, version, queue, ()));
            }
            i if i == ExtForeignToplevelListV1::interface().name => {
                cosmic.list = Some(registry.bind(name, 1, queue, ()));
            }
            // From 2 on, it describes the list's windows rather than its own.
            i if i == ZcosmicToplevelInfoV1::interface().name && version >= 2 => {
                let version = version.min(ZcosmicToplevelInfoV1::interface().version);
                cosmic.info = Some(registry.bind(name, version, queue, ()));
            }
            i if i == ZcosmicToplevelManagerV1::interface().name => {
                cosmic.manager = Some(registry.bind(name, 1, queue, ()));
            }
            i if i == WlSeat::interface().name && cosmic.seat.is_none() => {
                cosmic.seat = Some(registry.bind(name, 1, queue, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for State {
    fn event(
        state: &mut Self,
        manager: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
            let window = manager.get_window_by_uuid(uuid, queue, ());
            state.windows.insert(window.id(), Open::new(Window::Plasma(window)));
        }
    }
}

impl Dispatch<OrgKdePlasmaWindow, ()> for State {
    fn event(
        state: &mut Self,
        window: &OrgKdePlasmaWindow,
        event: org_kde_plasma_window::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            org_kde_plasma_window::Event::AppIdChanged { app_id } => {
                if let Some(open) = state.windows.get_mut(&window.id()) {
                    open.app_id = app_id;
                }
            }
            org_kde_plasma_window::Event::StateChanged { flags } => {
                if let Some(open) = state.windows.get_mut(&window.id()) {
                    open.skip_taskbar = flags & SKIP_TASKBAR != 0;
                }
                state.active(&window.id(), flags & ACTIVE != 0);
            }
            org_kde_plasma_window::Event::Unmapped => {
                state.windows.remove(&window.id());
                window.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            let id = toplevel.id();
            let cosmic = state.cosmic.info.as_ref().map(|info| info.get_cosmic_toplevel(&toplevel, queue, id.clone()));
            state.windows.insert(id, Open::new(Window::Cosmic(cosmic)));
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        toplevel: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                if let Some(open) = state.windows.get_mut(&toplevel.id()) {
                    open.app_id = app_id;
                }
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                if let Some(Open { window: Window::Cosmic(Some(cosmic)), .. }) = state.windows.remove(&toplevel.id()) {
                    cosmic.destroy();
                }
                toplevel.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZcosmicToplevelHandleV1, ObjectId> for State {
    fn event(
        state: &mut Self,
        _: &ZcosmicToplevelHandleV1,
        event: zcosmic_toplevel_handle_v1::Event,
        toplevel: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zcosmic_toplevel_handle_v1::Event::State { state: states } = event {
            state.active(toplevel, cosmic_states(&states).any(|s| s == COSMIC_ACTIVATED));
        }
    }
}

impl Dispatch<ZcosmicToplevelInfoV1, ()> for State {
    fn event(_: &mut Self, _: &ZcosmicToplevelInfoV1, _: zcosmic_toplevel_info_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZcosmicToplevelManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZcosmicToplevelManagerV1,
        _: zcosmic_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_exactly_whatever_the_case() {
        let names = ["vivaldi-stable".to_string(), "crx_abc".to_string()];
        assert!(matches("Vivaldi-Stable", &names));
        assert!(matches("crx_abc", &names));
        assert!(!matches("vivaldi", &names));
        assert!(!matches("crx_other", &names));
        assert!(!matches("", &["".to_string()]));
    }

    #[test]
    fn cosmic_states_are_read_as_u32s() {
        let bytes: Vec<u8> = [0u32, COSMIC_ACTIVATED].iter().flat_map(|s| s.to_ne_bytes()).collect();
        assert_eq!(cosmic_states(&bytes).collect::<Vec<_>>(), [0, COSMIC_ACTIVATED]);
    }
}
