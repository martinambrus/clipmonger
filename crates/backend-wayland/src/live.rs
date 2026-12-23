//! The live clipboard over data-control, looked at and replaced on one
//! connection.
//!
//! Data-control has no compare-and-set. The offer is read, a round trip
//! confirms that no newer selection was announced, and the replacement is set
//! right after: only a copy the compositor handles between those last two
//! requests is overwritten.

use std::io::Write as _;
use std::os::fd::{AsFd as _, AsRawFd as _};
use std::time::Instant;

use clipmonger_platform::live::{
    cleared_payloads, LiveClipboard, LiveSelection, Replaced, Replacement,
};
use clipmonger_platform::types::{
    CaptureEvent, CaptureOrigin, Error, FormatOffer, PayloadMap, Result, PASSWORD_HINT,
};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    event_created_child, Connection, Dispatch, EventQueue, Proxy as _, QueueHandle,
};

/// Wayland [`LiveClipboard`].
pub struct WlLive;

impl LiveClipboard for WlLive {
    fn open(&self, deadline: Instant) -> Result<Option<Box<dyn LiveSelection + '_>>> {
        let conn = Connection::connect_to_env().map_err(unavailable)?;
        let mut queue = conn.new_event_queue();
        let handle = queue.handle();
        conn.display().get_registry(&handle, ());
        let mut state = State::default();
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        let device = state.bind_device(&handle)?;
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        let Some(offer) = state.current.clone() else {
            return Ok(None);
        };
        let mimes = state.mimes_of(&offer.id());
        let event = CaptureEvent {
            source_apps: Vec::new(),
            native_sequence: None,
            initial: false,
            selection_indicator: None,
            sensitive: mimes.iter().any(|mime| mime == PASSWORD_HINT),
            offers: mimes
                .into_iter()
                .map(|mime| FormatOffer {
                    mime,
                    bytes_hint: None,
                })
                .collect(),
            origin: CaptureOrigin::Clipboard,
            ignored_app: false,
        };
        Ok(Some(Box::new(Selection {
            seen: state.selections,
            conn,
            queue,
            state,
            device,
            offer,
            event,
            deadline,
        })))
    }
}

fn unavailable(error: impl std::fmt::Display) -> Error {
    Error::Unavailable(format!("wayland clipboard: {error}"))
}

/// A round trip that gives up at `deadline`.
fn roundtrip(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Result<()> {
    state.synced = false;
    conn.display().sync(&queue.handle(), ());
    loop {
        queue.dispatch_pending(state).map_err(unavailable)?;
        if state.synced {
            return Ok(());
        }
        queue.flush().map_err(unavailable)?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| Error::Timeout("wayland clipboard did not answer".into()))?;
        if wait_readable(guard.connection_fd().as_raw_fd(), left)? {
            guard.read().map_err(unavailable)?;
        }
    }
}

#[allow(unsafe_code)]
fn wait_readable(fd: i32, timeout: std::time::Duration) -> Result<bool> {
    let millis = i32::try_from(timeout.as_millis().saturating_add(1)).unwrap_or(i32::MAX);
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // Safety: poll borrows one valid descriptor for this call.
    let ready = unsafe { libc::poll(&raw mut poll, 1, millis) };
    if ready < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(unavailable(error));
        }
    }
    Ok(ready > 0)
}

struct Selection {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    device: Device,
    offer: Offer,
    /// Selections announced when the content was taken.
    seen: u64,
    event: CaptureEvent,
    deadline: Instant,
}

impl LiveSelection for Selection {
    fn event(&self) -> &CaptureEvent {
        &self.event
    }

    fn read(&mut self, mime: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let (reader, writer) = std::io::pipe().map_err(unavailable)?;
        match &self.offer {
            Offer::Ext(offer) => offer.receive(mime.to_string(), writer.as_fd()),
            Offer::Wlr(offer) => offer.receive(mime.to_string(), writer.as_fd()),
        }
        self.conn.flush().map_err(unavailable)?;
        // Ours must be closed, or the pipe never ends.
        drop(writer);
        crate::read_deadline::read_pipe(reader, max_bytes, self.deadline)
    }

    fn replace_if_unchanged(mut self: Box<Self>, with: Replacement<'_>) -> Replaced {
        if roundtrip(&self.conn, &mut self.queue, &mut self.state, self.deadline).is_err() {
            return Replaced::Unknown;
        }
        // Wayland has no compare-and-write: a copy made from here on is replaced.
        if self.state.selections != self.seen {
            return Replaced::Changed;
        }
        let payloads = match with {
            Replacement::Empty => {
                let mut cleared = cleared_payloads();
                cleared.push(("UTF8_STRING".to_string(), Vec::new()));
                cleared
            }
            Replacement::Content(payloads) => crate::transfer::with_text_twin(payloads),
        };
        let mimes: Vec<String> = payloads.iter().map(|(mime, _)| mime.clone()).collect();
        self.state.serving = payloads;
        let handle = self.queue.handle();
        self.device.set_selection(&self.state, &handle, mimes);
        let outcome = roundtrip(&self.conn, &mut self.queue, &mut self.state, self.deadline);
        let Selection {
            mut queue,
            mut state,
            ..
        } = *self;
        // The connection lives as long as the clipboard holds our source.
        let serving = std::thread::Builder::new()
            .name("wayland-cleared".into())
            .spawn(
                move || {
                    while !state.cancelled && queue.blocking_dispatch(&mut state).is_ok() {}
                },
            );
        match (outcome, serving) {
            (Ok(()), Ok(_)) => Replaced::Done,
            _ => Replaced::Unknown,
        }
    }
}

enum Manager {
    Ext(ext_manager::ExtDataControlManagerV1),
    Wlr(wlr_manager::ZwlrDataControlManagerV1),
}

enum Device {
    Ext(ext_device::ExtDataControlDeviceV1),
    Wlr(wlr_device::ZwlrDataControlDeviceV1),
}

impl Device {
    fn set_selection(&self, state: &State, handle: &QueueHandle<State>, mimes: Vec<String>) {
        match (self, &state.manager) {
            (Device::Ext(device), Some(Manager::Ext(manager))) => {
                let source = manager.create_data_source(handle, ());
                for mime in mimes {
                    source.offer(mime);
                }
                device.set_selection(Some(&source));
            }
            (Device::Wlr(device), Some(Manager::Wlr(manager))) => {
                let source = manager.create_data_source(handle, ());
                for mime in mimes {
                    source.offer(mime);
                }
                device.set_selection(Some(&source));
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
enum Offer {
    Ext(ext_offer::ExtDataControlOfferV1),
    Wlr(wlr_offer::ZwlrDataControlOfferV1),
}

impl Offer {
    fn id(&self) -> ObjectId {
        match self {
            Offer::Ext(offer) => offer.id(),
            Offer::Wlr(offer) => offer.id(),
        }
    }
}

#[derive(Default)]
struct State {
    synced: bool,
    seat: Option<WlSeat>,
    manager: Option<Manager>,
    offers: Vec<(ObjectId, Vec<String>)>,
    current: Option<Offer>,
    selections: u64,
    serving: PayloadMap,
    cancelled: bool,
}

impl State {
    fn bind_device(&self, handle: &QueueHandle<State>) -> Result<Device> {
        let seat = self.seat.as_ref().ok_or_else(|| unavailable("no seat"))?;
        match &self.manager {
            Some(Manager::Ext(manager)) => {
                Ok(Device::Ext(manager.get_data_device(seat, handle, ())))
            }
            Some(Manager::Wlr(manager)) => {
                Ok(Device::Wlr(manager.get_data_device(seat, handle, ())))
            }
            None => Err(unavailable("no data-control")),
        }
    }

    fn mimes_of(&self, offer: &ObjectId) -> Vec<String> {
        self.offers
            .iter()
            .find(|(id, _)| id == offer)
            .map(|(_, mimes)| mimes.clone())
            .unwrap_or_default()
    }

    fn offered(&mut self, offer: &ObjectId, mime: String) {
        match self.offers.iter_mut().find(|(id, _)| id == offer) {
            Some((_, mimes)) => mimes.push(mime),
            None => self.offers.push((offer.clone(), vec![mime])),
        }
    }

    fn selected(&mut self, offer: Option<Offer>) {
        self.current = offer;
        self.selections += 1;
    }

    /// Answer a paste of what we put on the clipboard.
    fn send(&self, mime: &str, fd: std::os::fd::OwnedFd) {
        let Some((_, bytes)) = self.serving.iter().find(|(offered, _)| offered == mime) else {
            return;
        };
        let bytes = bytes.clone();
        // A reader that stops reading must not stop the next one.
        let _ = std::thread::Builder::new()
            .name("wayland-send".into())
            .spawn(move || {
                let _ = std::fs::File::from(fd).write_all(&bytes);
            });
    }
}

impl Dispatch<WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        if interface == WlSeat::interface().name && state.seat.is_none() {
            state.seat = Some(registry.bind(name, 1, handle, ()));
        } else if interface == ext_manager::ExtDataControlManagerV1::interface().name {
            state.manager = Some(Manager::Ext(registry.bind(name, 1, handle, ())));
        } else if interface == wlr_manager::ZwlrDataControlManagerV1::interface().name
            && state.manager.is_none()
        {
            state.manager = Some(Manager::Wlr(registry.bind(name, 1, handle, ())));
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.synced = true;
        }
    }
}

macro_rules! ignore_events {
    ($($object:ty),*) => {$(
        impl Dispatch<$object, ()> for State {
            fn event(
                _: &mut Self,
                _: &$object,
                _: <$object as wayland_client::Proxy>::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

ignore_events!(
    WlSeat,
    ext_manager::ExtDataControlManagerV1,
    wlr_manager::ZwlrDataControlManagerV1
);

/// The two data-control protocols differ only in their names.
macro_rules! data_control {
    ($variant:ident, $device:ident, $device_type:ident, $offer:ident, $offer_type:ident,
     $source:ident, $source_type:ident) => {
        impl Dispatch<$device::$device_type, ()> for State {
            fn event(
                state: &mut Self,
                _: &$device::$device_type,
                event: $device::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $device::Event::Selection { id } = event {
                    state.selected(id.map(Offer::$variant));
                }
            }

            event_created_child!(State, $device::$device_type, [
                $device::EVT_DATA_OFFER_OPCODE => ($offer::$offer_type, ()),
            ]);
        }

        impl Dispatch<$offer::$offer_type, ()> for State {
            fn event(
                state: &mut Self,
                offer: &$offer::$offer_type,
                event: $offer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $offer::Event::Offer { mime_type } = event {
                    state.offered(&offer.id(), mime_type);
                }
            }
        }

        impl Dispatch<$source::$source_type, ()> for State {
            fn event(
                state: &mut Self,
                _: &$source::$source_type,
                event: $source::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $source::Event::Send { mime_type, fd } => state.send(&mime_type, fd),
                    $source::Event::Cancelled => state.cancelled = true,
                    _ => {}
                }
            }
        }
    };
}

data_control!(
    Ext,
    ext_device,
    ExtDataControlDeviceV1,
    ext_offer,
    ExtDataControlOfferV1,
    ext_source,
    ExtDataControlSourceV1
);
data_control!(
    Wlr,
    wlr_device,
    ZwlrDataControlDeviceV1,
    wlr_offer,
    ZwlrDataControlOfferV1,
    wlr_source,
    ZwlrDataControlSourceV1
);

use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1 as ext_device, ext_data_control_manager_v1 as ext_manager,
    ext_data_control_offer_v1 as ext_offer, ext_data_control_source_v1 as ext_source,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1 as wlr_device, zwlr_data_control_manager_v1 as wlr_manager,
    zwlr_data_control_offer_v1 as wlr_offer, zwlr_data_control_source_v1 as wlr_source,
};
