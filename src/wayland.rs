//! What winit doesn't do on Wayland: files dropped on the window, and pictures on the clipboard.
//!
//! The compositor sends drops only to the client whose window they are over, so this shares the
//! window's connection, with an event queue and a thread of its own (as egui's clipboard,
//! smithay-clipboard, does). Anything wrong sent here ends the whole app's connection: what the
//! protocol only allows sometimes is asked for only then.

use std::collections::HashMap;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wayland_client::backend::{Backend, ObjectId, WaylandError};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child};
use wgpu::rwh::{DisplayHandle, RawDisplayHandle};

const FILES: &str = "text/uri-list";
const PNG: &str = "image/png";
/// Tells our own pictures on the clipboard from others (with the copy's number).
const OURS: &str = "application/x-hdrview-copy-";
/// The longest list of files taken.
const MAX_LIST: usize = 1 << 20;
/// How long another app has to send its list, or take some more of a picture.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long the compositor has to put a picture on the clipboard.
const COPYING: Duration = Duration::from_secs(2);
/// What is on the clipboard is told again about when the keyboard's focus comes: within this, it
/// isn't taken for a change.
const FOCUSING: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Files are (or no longer are) dragged over the window.
    Hover(bool),
    /// A `text/uri-list` was dropped, or it couldn't be read.
    Dropped(Result<Vec<u8>, String>),
    /// The picture with this number is on the clipboard, or why it isn't.
    Copied(u64, Result<(), String>),
}

struct Copy {
    id: u64,
    png: Arc<[u8]>,
    /// [`Link::clipboard_changes`] when it was asked for.
    changes: u64,
}

/// The shared connection. It must be stopped (or dropped) before the window's display goes.
pub struct Link {
    events: Receiver<Event>,
    copies: Sender<Copy>,
    changes: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    wake: PipeWriter,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// `None` unless `display` is Wayland's. `repaint` runs (on its thread) after each event.
    pub fn new(display: DisplayHandle<'_>, repaint: impl Fn() + Send + 'static) -> Option<Link> {
        let RawDisplayHandle::Wayland(handle) = display.as_raw() else { return None };
        // SAFETY: the handle is the window's open display. The backend (a guest: it doesn't close
        // it) is only used on the thread below, that `Link` joins; the app stops its `Link` as it
        // exits, when eframe still has its window and event loop.
        let backend = unsafe { Backend::from_foreign_display(handle.display.as_ptr().cast()) };
        match Link::start(backend, repaint) {
            Ok(link) => Some(link),
            Err(e) => {
                log::warn!("no drag and drop, nor copying pictures: {e}");
                None
            }
        }
    }

    fn start(backend: Backend, repaint: impl Fn() + Send + 'static) -> io::Result<Link> {
        let (woken, wake) = io::pipe()?;
        set_nonblocking(&woken)?;
        set_nonblocking(&wake)?;
        let (to_app, events) = channel();
        let (copies, copy_rx) = channel();
        let (changes, stop) = (Arc::<AtomicU64>::default(), Arc::<AtomicBool>::default());
        let (theirs, stopped) = (changes.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("wayland".into()).spawn(move || {
            let send = Box::new(move |e| {
                let _ = to_app.send(e);
                repaint();
            });
            if let Err(e) = run(Connection::from_backend(backend), &woken, &copy_rx, &stopped, theirs, send) {
                log::warn!("drag and drop, and copying pictures, have stopped: {e}");
            }
        })?;
        Ok(Link { events, copies, changes, stop, wake, thread: Some(thread) })
    }

    pub fn poll(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// How often something else is known to have been put on the clipboard.
    pub fn clipboard_changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// Put a picture on the clipboard, unless it has changed since it was asked for, at `changes`
    /// ([`Event::Copied`] follows). Returns whether it was asked for.
    pub fn copy(&self, id: u64, png: Vec<u8>, changes: u64) -> bool {
        let asked = self.copies.send(Copy { id, png: png.into(), changes }).is_ok();
        self.wake();
        asked
    }

    fn wake(&self) {
        let _ = (&self.wake).write(&[0]); // (full: it is about to wake anyway)
    }

    /// End the thread, and with it all use of the display.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop();
    }
}

fn set_nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: fcntl on a file descriptor that is open, as `fd` is borrowed.
    let ok = unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Wait for one of `fds`, for up to `timeout` (`None`: as long as it takes).
fn poll_fds(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> io::Result<()> {
    let ms = timeout.map_or(-1, |t| i32::try_from(t.as_millis() + 1).unwrap_or(i32::MAX));
    // SAFETY: `fds` is a valid array of its length, of descriptors that its maker keeps open.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } {
        -1 if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted => Err(io::Error::last_os_error()),
        -1 => {
            fds.iter_mut().for_each(|f| f.revents = 0);
            Ok(())
        }
        _ => Ok(()),
    }
}

fn poll_fd(fd: &impl AsRawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 }
}

/// A list another app is sending.
struct Reading<R> {
    from: R,
    data: Vec<u8>,
    until: Instant,
}

impl<R: Read> Reading<R> {
    /// Take in what there is; returns the whole list (or what went wrong) once it is over.
    fn read(&mut self, now: Instant) -> Option<Result<Vec<u8>, String>> {
        let mut part = [0; 4096];
        loop {
            match self.from.read(&mut part) {
                Ok(0) => return Some(Ok(std::mem::take(&mut self.data))),
                Ok(n) if self.data.len() + n > MAX_LIST => return Some(Err("the list of files is too long".into())),
                Ok(n) => self.data.extend_from_slice(&part[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    return (now >= self.until).then(|| Err("the other app didn't say what was dropped".into()));
                }
                Err(e) => return Some(Err(e.to_string())),
            }
        }
    }
}

/// How far a drag has come. Its list may be there before or after the drop.
#[derive(Debug, Default)]
struct Progress {
    dropped: bool,
    /// The compositor lets it be copied here. (It has its last say before the drop.)
    allowed: bool,
    list: Option<Result<Vec<u8>, String>>,
}

#[derive(Debug, PartialEq)]
enum Next {
    Wait,
    /// It was dropped, but not for us.
    Ignore,
    Take(Result<Vec<u8>, String>),
}

impl Progress {
    fn next(&mut self) -> Next {
        match (self.dropped, self.allowed) {
            (false, _) => Next::Wait,
            (true, false) => Next::Ignore,
            (true, true) => self.list.take().map_or(Next::Wait, Next::Take),
        }
    }
}

/// What an offer (of a drag, or of the clipboard) has.
#[derive(Default)]
struct Offered(Mutex<(Vec<String>, bool)>);

impl Offered {
    fn has(&self, mime: &str) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0.iter().any(|m| m == mime)
    }

    /// Whether the compositor has chosen that it be copied.
    fn is_copy(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1
    }
}

struct Drag {
    /// The data device it is on.
    device: ObjectId,
    offer: wl_data_offer::WlDataOffer,
    progress: Progress,
    reading: Option<Reading<PipeReader>>,
}

struct Seat {
    seat: wl_seat::WlSeat,
    device: wl_data_device::WlDataDevice,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    /// Of its last key or button, which shows that a copy was asked for.
    serial: u32,
    /// Since when the window has its keyboard focus.
    focused: Option<Instant>,
    /// What is on the clipboard.
    selection: Option<wl_data_offer::WlDataOffer>,
}

impl Seat {
    fn release(self) {
        if let Some(k) = self.keyboard.filter(|k| k.version() >= 3) {
            k.release();
        }
        if let Some(p) = self.pointer.filter(|p| p.version() >= 3) {
            p.release();
        }
        if let Some(offer) = self.selection {
            offer.destroy();
        }
        if self.device.version() >= 2 {
            self.device.release();
        }
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }
}

/// A picture that was put on the clipboard, until the compositor says so.
struct Pending {
    id: u64,
    source: ObjectId,
    until: Instant,
}

struct State {
    manager: wl_data_device_manager::WlDataDeviceManager,
    /// By their global's name.
    seats: HashMap<u32, Seat>,
    /// The seat used last.
    latest: Option<u32>,
    drag: Option<Drag>,
    sources: Vec<wl_data_source::WlDataSource>,
    pending: Option<Pending>,
    changes: Arc<AtomicU64>,
    send: Box<dyn Fn(Event)>,
}

fn run(
    conn: Connection,
    woken: &PipeReader,
    copies: &Receiver<Copy>,
    stop: &AtomicBool,
    changes: Arc<AtomicU64>,
    send: Box<dyn Fn(Event)>,
) -> Result<(), String> {
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let manager = globals.bind(&qh, 1..=3, ()).map_err(|e| e.to_string())?;
    let mut state =
        State { manager, seats: HashMap::new(), latest: None, drag: None, sources: Vec::new(), pending: None, changes, send };
    for g in globals.contents().clone_list().into_iter().filter(|g| g.interface == wl_seat::WlSeat::interface().name) {
        state.add_seat(globals.registry(), g.name, g.version, &qh);
    }
    log::debug!("drag and drop is on");
    while !stop.load(Ordering::Acquire) {
        queue.dispatch_pending(&mut state).map_err(|e| e.to_string())?;
        while let Ok(copy) = copies.try_recv() {
            state.copy(copy, &qh);
        }
        state.advance(Instant::now());
        let full = match queue.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => true,
            Err(e) => return Err(e.to_string()),
        };
        // (`None`: there is more to dispatch)
        let Some(guard) = queue.prepare_read() else { continue };
        let events = if full { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN };
        let mut fds = vec![poll_fd(&guard.connection_fd(), events), poll_fd(woken, libc::POLLIN)];
        fds.extend(state.reading().map(|r| poll_fd(&r.from, libc::POLLIN)));
        let polled = poll_fds(&mut fds, state.timeout(Instant::now()));
        // (others that read the connection wait for the guard to be used or dropped)
        if polled.is_ok() && fds[0].revents & !libc::POLLOUT != 0 {
            match guard.read() {
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                read => drop(read.map_err(|e| e.to_string())?),
            }
        } else {
            drop(guard);
        }
        polled.map_err(|e| e.to_string())?;
        let mut bytes = [0; 64];
        while matches!((&mut &*woken).read(&mut bytes), Ok(n) if n > 0) {}
    }
    state.end_drag();
    state.sources.drain(..).for_each(|s| s.destroy());
    state.seats.drain().for_each(|(_, s)| s.release());
    let _ = queue.flush();
    Ok(())
}

impl State {
    fn add_seat(&mut self, registry: &wl_registry::WlRegistry, name: u32, version: u32, qh: &QueueHandle<State>) {
        let seat: wl_seat::WlSeat = registry.bind(name, version.min(5), qh, name);
        let device = self.manager.get_data_device(&seat, qh, name);
        self.seats.insert(name, Seat { seat, device, keyboard: None, pointer: None, serial: 0, focused: None, selection: None });
    }

    fn remove_seat(&mut self, name: u32) {
        let Some(seat) = self.seats.remove(&name) else { return };
        if self.drag.as_ref().is_some_and(|d| d.device == seat.device.id()) {
            self.end_drag();
        }
        seat.release();
        self.latest = self.latest.filter(|l| *l != name);
    }

    /// Something was pressed.
    fn used(&mut self, name: u32, serial: u32) {
        if let Some(seat) = self.seats.get_mut(&name) {
            seat.serial = serial;
            self.latest = Some(name);
        }
    }

    fn reading(&self) -> Option<&Reading<PipeReader>> {
        self.drag.as_ref().and_then(|d| d.reading.as_ref())
    }

    /// Until something has taken too long.
    fn timeout(&self, now: Instant) -> Option<Duration> {
        let until = [self.reading().map(|r| r.until), self.pending.as_ref().map(|p| p.until)];
        until.into_iter().flatten().min().map(|t| t.saturating_duration_since(now))
    }

    /// A drag has come over the window.
    fn enter(&mut self, device: ObjectId, serial: u32, offer: wl_data_offer::WlDataOffer) {
        self.end_drag();
        let files = offer.data::<Offered>().is_some_and(|o| o.has(FILES));
        offer.accept(serial, files.then(|| FILES.into()));
        let mut drag = Drag { device, offer, progress: Progress::default(), reading: None };
        if files {
            if drag.offer.version() >= 3 {
                drag.offer.set_actions(DndAction::Copy, DndAction::Copy);
            }
            // (asked for now, it is there by the drop)
            match io::pipe().and_then(|(from, to)| set_nonblocking(&from).map(|()| (from, to))) {
                Ok((from, to)) => {
                    drag.offer.receive(FILES.into(), to.as_fd());
                    drag.reading = Some(Reading { from, data: Vec::new(), until: Instant::now() + PATIENCE });
                }
                Err(e) => drag.progress.list = Some(Err(e.to_string())),
            }
            (self.send)(Event::Hover(true));
        }
        self.drag = Some(drag);
    }

    fn end_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            drag.offer.destroy();
            (self.send)(Event::Hover(false));
        }
    }

    /// Go on with the drag and the picture being copied.
    fn advance(&mut self, now: Instant) {
        if let Some(p) = self.pending.take_if(|p| now >= p.until) {
            (self.send)(Event::Copied(p.id, Err("the system didn't put it on the clipboard".into())));
        }
        let Some(drag) = &mut self.drag else { return };
        if let Some(list) = drag.reading.as_mut().and_then(|r| r.read(now)) {
            drag.reading = None;
            drag.progress.list = Some(list);
        }
        match drag.progress.next() {
            Next::Wait => {}
            Next::Ignore => self.end_drag(),
            Next::Take(list) => {
                // (allowed now: it was accepted and dropped, and its action was chosen)
                if list.is_ok() && drag.offer.version() >= 3 {
                    drag.offer.finish();
                }
                self.end_drag();
                (self.send)(Event::Dropped(list));
            }
        }
    }

    fn copy(&mut self, copy: Copy, qh: &QueueHandle<State>) {
        if let Some(p) = self.pending.take() {
            (self.send)(Event::Copied(p.id, Err("something else was copied".into())));
        }
        let seat = self.latest.and_then(|l| self.seats.get(&l)).filter(|s| s.focused.is_some());
        let problem = match seat {
            _ if self.changes.load(Ordering::Acquire) != copy.changes => "something else was copied",
            None => "hdrview has to be the active window",
            Some(seat) => {
                let source = self.manager.create_data_source(qh, copy.png);
                source.offer(PNG.into());
                source.offer(format!("{OURS}{}", copy.id));
                seat.device.set_selection(Some(&source), seat.serial);
                self.pending = Some(Pending { id: copy.id, source: source.id(), until: Instant::now() + COPYING });
                self.sources.push(source);
                return;
            }
        };
        (self.send)(Event::Copied(copy.id, Err(problem.into())));
    }

    /// Something (or nothing) is on the clipboard.
    fn selection(&mut self, name: u32, offer: Option<wl_data_offer::WlDataOffer>) {
        let ours = |id: u64| offer.as_ref().and_then(|o| o.data::<Offered>()).is_some_and(|o| o.has(&format!("{OURS}{id}")));
        if let Some(p) = self.pending.take_if(|p| ours(p.id)) {
            (self.send)(Event::Copied(p.id, Ok(())));
        } else if self.seats.get(&name).and_then(|s| s.focused).is_some_and(|since| since.elapsed() > FOCUSING) {
            self.changes.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(seat) = self.seats.get_mut(&name) {
            if let Some(old) = std::mem::replace(&mut seat.selection, offer) {
                old.destroy();
            }
        } else if let Some(offer) = offer {
            offer.destroy();
        }
    }
}

/// Write `png` for another app, on a thread of its own: it may be slow to take it.
fn give(fd: OwnedFd, png: Arc<[u8]>) {
    let spawned = std::thread::Builder::new().name("paste".into()).spawn(move || {
        if let Err(e) = write_all(fd.into(), &png, PATIENCE) {
            log::debug!("a copied picture wasn't taken: {e}");
        }
    });
    if let Err(e) = spawned {
        log::warn!("paste thread: {e}");
    }
}

/// Write all of `data`, unless for `patience` none of it is taken.
fn write_all(mut to: PipeWriter, mut data: &[u8], patience: Duration) -> io::Result<()> {
    set_nonblocking(&to)?;
    while !data.is_empty() {
        match to.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [poll_fd(&to, libc::POLLOUT)];
                let since = Instant::now();
                poll_fds(&mut fds, Some(patience))?;
                if fds[0].revents == 0 && since.elapsed() >= patience {
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(state: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &GlobalListContents, _: &Connection, qh: &QueueHandle<Self>) {
        match event {
            wl_registry::Event::Global { name, interface, version } if interface == wl_seat::WlSeat::interface().name => {
                state.add_seat(registry, name, version, qh);
            }
            wl_registry::Event::GlobalRemove { name } => state.remove_seat(name),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_data_device_manager::WlDataDeviceManager);

/// User data here and below: the seat's global.
impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(state: &mut Self, wl_seat: &wl_seat::WlSeat, event: wl_seat::Event, name: &u32, _: &Connection, qh: &QueueHandle<Self>) {
        let Some(seat) = state.seats.get_mut(name) else { return };
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(has) } = event else { return };
        if !has.contains(wl_seat::Capability::Keyboard) {
            seat.focused = None;
            if let Some(k) = seat.keyboard.take().filter(|k| k.version() >= 3) {
                k.release();
            }
        } else if seat.keyboard.is_none() {
            seat.keyboard = Some(wl_seat.get_keyboard(qh, *name));
        }
        if !has.contains(wl_seat::Capability::Pointer) {
            if let Some(p) = seat.pointer.take().filter(|p| p.version() >= 3) {
                p.release();
            }
        } else if seat.pointer.is_none() {
            seat.pointer = Some(wl_seat.get_pointer(qh, *name));
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, u32> for State {
    fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, name: &u32, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Enter { serial, .. } => {
                state.used(*name, serial);
                if let Some(seat) = state.seats.get_mut(name) {
                    seat.focused = Some(Instant::now());
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                if let Some(seat) = state.seats.get_mut(name) {
                    seat.focused = None;
                }
            }
            wl_keyboard::Event::Key { serial, .. } => state.used(*name, serial),
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, u32> for State {
    fn event(state: &mut Self, _: &wl_pointer::WlPointer, event: wl_pointer::Event, name: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button { serial, .. } = event {
            state.used(*name, serial);
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, u32> for State {
    fn event(state: &mut Self, device: &wl_data_device::WlDataDevice, event: wl_data_device::Event, name: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let ours = state.drag.as_ref().is_some_and(|d| d.device == device.id());
        match event {
            wl_data_device::Event::Enter { serial, id: Some(offer), .. } => state.enter(device.id(), serial, offer),
            // (one that was dropped is still read)
            wl_data_device::Event::Leave if ours && state.drag.as_ref().is_some_and(|d| !d.progress.dropped) => state.end_drag(),
            wl_data_device::Event::Drop if ours => {
                if let Some(drag) = &mut state.drag {
                    let offered = drag.offer.data::<Offered>();
                    let chosen = drag.offer.version() < 3 || offered.is_some_and(Offered::is_copy);
                    drag.progress.allowed = chosen && offered.is_some_and(|o| o.has(FILES));
                    drag.progress.dropped = true;
                }
                (state.send)(Event::Hover(false));
            }
            wl_data_device::Event::Selection { id } => state.selection(*name, id),
            _ => {}
        }
    }

    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, Offered::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, Offered> for State {
    fn event(_: &mut Self, _: &wl_data_offer::WlDataOffer, event: wl_data_offer::Event, offered: &Offered, _: &Connection, _: &QueueHandle<Self>) {
        let mut offered = offered.0.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            wl_data_offer::Event::Offer { mime_type } => offered.0.push(mime_type),
            wl_data_offer::Event::Action { dnd_action } => offered.1 = dnd_action == WEnum::Value(DndAction::Copy),
            _ => {}
        }
    }
}

/// User data: the picture.
impl Dispatch<wl_data_source::WlDataSource, Arc<[u8]>> for State {
    fn event(state: &mut Self, source: &wl_data_source::WlDataSource, event: wl_data_source::Event, png: &Arc<[u8]>, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } if mime_type == PNG => give(fd, png.clone()),
            wl_data_source::Event::Cancelled => {
                if let Some(p) = state.pending.take_if(|p| p.source == source.id()) {
                    (state.send)(Event::Copied(p.id, Err("the system didn't put it on the clipboard".into())));
                }
                state.sources.retain(|s| s != source);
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
    fn a_drop_is_taken_once_it_is_dropped_allowed_and_read() {
        let list = || Some(Ok(b"file:///a.png".to_vec()));
        // read before the drop, or after it
        let mut p = Progress { list: list(), ..Default::default() };
        assert_eq!(p.next(), Next::Wait);
        (p.dropped, p.allowed) = (true, true);
        assert_eq!(p.next(), Next::Take(list().unwrap()));
        let mut p = Progress { dropped: true, allowed: true, list: None };
        assert_eq!(p.next(), Next::Wait);
        p.list = Some(Err("no".into()));
        assert_eq!(p.next(), Next::Take(Err("no".into())));
        // for something else than copying
        assert_eq!(Progress { dropped: true, allowed: false, list: list() }.next(), Next::Ignore);
    }

    #[test]
    fn lists_are_read_in_parts_up_to_a_size_and_a_time() {
        let (from, mut to) = io::pipe().unwrap();
        set_nonblocking(&from).unwrap();
        let now = Instant::now();
        let mut r = Reading { from, data: Vec::new(), until: now + PATIENCE };
        assert_eq!(r.read(now), None);
        to.write_all(b"file:///a").unwrap();
        assert_eq!(r.read(now), None);
        to.write_all(b".png").unwrap();
        drop(to);
        assert_eq!(r.read(now), Some(Ok(b"file:///a.png".to_vec())));

        let (from, _to) = io::pipe().unwrap();
        set_nonblocking(&from).unwrap();
        let mut r = Reading { from, data: Vec::new(), until: now };
        assert!(matches!(r.read(now), Some(Err(_))), "it took too long");
        let mut r = Reading { from: io::repeat(b'a'), data: Vec::new(), until: now + PATIENCE };
        assert!(matches!(r.read(now), Some(Err(_))), "it is too long");
    }

    #[test]
    fn pictures_are_written_whole_unless_nothing_takes_them() {
        let data: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        let (mut from, to) = io::pipe().unwrap();
        let reader = std::thread::spawn(move || {
            let mut all = Vec::new();
            from.read_to_end(&mut all).map(|_| all)
        });
        write_all(to, &data, PATIENCE).unwrap();
        assert!(reader.join().unwrap().unwrap() == data);

        let (_from, to) = io::pipe().unwrap();
        assert_eq!(write_all(to, &data, Duration::from_millis(50)).unwrap_err().kind(), io::ErrorKind::TimedOut);
        let (from, to) = io::pipe().unwrap();
        drop(from);
        assert_eq!(write_all(to, &data, PATIENCE).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }
}
