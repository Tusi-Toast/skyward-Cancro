//! The adb function over USB through FunctionFS, set up the way the
//! recovery's own adbd sets it up, and moving the phone's USB between what
//! it offers at rest and sideload with the init rules the recovery ramdisk
//! has.

use crate::adb::Link;
use anyhow::{bail, ensure, Context, Result};
use skyward_sys::set_prop;
use skyward_sys::usb::{resting, set, switch};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use zerocopy::little_endian::{U16, U32};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

const EP0: &str = "/dev/usb-ffs/adb/ep0";
/// Bulk out, computer to phone.
const EP_OUT: &str = "/dev/usb-ffs/adb/ep1";
/// Bulk in, phone to computer.
const EP_IN: &str = "/dev/usb-ffs/adb/ep2";

/// How long init gets to carry out a change of USB configuration.
const SWITCH: Duration = Duration::from_secs(10);

/// The USB configuration that hands Skyward the adb function for sideload:
/// init rebuilds the FunctionFS instance and leaves the port disabled.
const SIDELOAD: &str = "sideload";

// From linux/usb/functionfs.h and linux/usb/ch9.h.
//
// This kernel is 3.4 (cancro), which only knows the original descriptors
// header: magic 1, then the full-speed and high-speed descriptor counts and
// the descriptors themselves. The V2 header (magic 3, with super-speed and
// MS OS descriptors) arrived with 3.8; a 3.4 kernel answers a V2 blob with
// EINVAL, which is what every sideload attempt before v145 ran into.
const DESCRIPTORS_MAGIC: u32 = 1;
const STRINGS_MAGIC: u32 = 2;
const DT_INTERFACE: u8 = 4;
const DT_ENDPOINT: u8 = 5;
const DIR_IN: u8 = 0x80;
const XFER_BULK: u8 = 2;

const ADB_CLASS: u8 = 0xff;
const ADB_SUBCLASS: u8 = 0x42;
const ADB_PROTOCOL: u8 = 1;

const BIND: u8 = 0;
const UNBIND: u8 = 1;
const ENABLE: u8 = 2;
const DISABLE: u8 = 3;
const SETUP: u8 = 4;
const SUSPEND: u8 = 5;
const RESUME: u8 = 6;

#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct InterfaceDesc {
    length: u8,
    descriptor_type: u8,
    interface_number: u8,
    alternate_setting: u8,
    num_endpoints: u8,
    interface_class: u8,
    interface_subclass: u8,
    interface_protocol: u8,
    interface: u8,
}

#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct EndpointDesc {
    length: u8,
    descriptor_type: u8,
    endpoint_address: u8,
    attributes: u8,
    max_packet_size: U16,
    interval: u8,
}

#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct Function {
    interface: InterfaceDesc,
    source: EndpointDesc,
    sink: EndpointDesc,
}

#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct Descriptors {
    magic: U32,
    length: U32,
    fs_count: U32,
    hs_count: U32,
    fs: Function,
    hs: Function,
}

#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct Strings {
    magic: U32,
    length: U32,
    str_count: U32,
    lang_count: U32,
    lang: U16,
    text_length: U16,
    text: [u8; 26],
}

/// usb_functionfs_event: the setup packet, then the event's type.
#[derive(FromBytes, KnownLayout, Immutable)]
#[repr(C)]
struct Event {
    request_type: u8,
    request: u8,
    value: U16,
    index: U16,
    length: U16,
    kind: u8,
    pad: [u8; 3],
}

// The sizes the kernel's own definitions come to.
const _: () = assert!(size_of::<Descriptors>() == 62);
const _: () = assert!(size_of::<Strings>() == 46);
const _: () = assert!(size_of::<Event>() == 12);

fn interface() -> InterfaceDesc {
    InterfaceDesc {
        length: 9,
        descriptor_type: DT_INTERFACE,
        interface_number: 0,
        alternate_setting: 0,
        num_endpoints: 2,
        interface_class: ADB_CLASS,
        interface_subclass: ADB_SUBCLASS,
        interface_protocol: ADB_PROTOCOL,
        interface: 1,
    }
}

fn endpoint(address: u8, max_packet_size: u16) -> EndpointDesc {
    EndpointDesc {
        length: 7,
        descriptor_type: DT_ENDPOINT,
        endpoint_address: address,
        attributes: XFER_BULK,
        max_packet_size: U16::new(max_packet_size),
        interval: 0,
    }
}

fn function(max_packet_size: u16) -> Function {
    Function { interface: interface(), source: endpoint(1, max_packet_size), sink: endpoint(2 | DIR_IN, max_packet_size) }
}

fn descriptors() -> Vec<u8> {
    let fs = function(64).as_bytes().to_vec();
    let hs = function(512).as_bytes().to_vec();
    let mut blob = Vec::with_capacity(16 + fs.len() + hs.len());
    blob.extend_from_slice(&DESCRIPTORS_MAGIC.to_le_bytes());
    blob.extend_from_slice(&(16u32 + fs.len() as u32 + hs.len() as u32).to_le_bytes());
    blob.extend_from_slice(&3u32.to_le_bytes());
    blob.extend_from_slice(&3u32.to_le_bytes());
    blob.extend_from_slice(&fs);
    blob.extend_from_slice(&hs);
    blob
}

fn strings() -> Vec<u8> {
    // 3.4's __ffs_data_got_strings takes each string as a NUL-terminated
    // byte string and finds the end with strnlen — not the UTF-16 with a
    // 16-bit length that later kernels use. The block is the 16-byte header,
    // the language id, then `str_count` such strings, with nothing after
    // the last NUL (`if (unlikely(len)) goto error`). `length` must equal
    // the number of bytes written in this one call.
    let name = b"ADB Interface\0";
    let mut blob = Vec::with_capacity(18 + name.len());
    blob.extend_from_slice(&STRINGS_MAGIC.to_le_bytes());
    blob.extend_from_slice(&(18u32 + name.len() as u32).to_le_bytes());
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&1u32.to_le_bytes());
    blob.extend_from_slice(&0x0409u16.to_le_bytes());
    blob.extend_from_slice(name);
    blob
}

/// What the endpoints' users and the control thread share.
#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// The computer has configured the function, so the endpoints work.
    enabled: bool,
    /// The installer waits for the computer to start sending, which may
    /// take as long as the person takes.
    accepting: bool,
    cancelled: bool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("the USB state lock is never poisoned")
    }

    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// Whether the installer waits for the computer to start sending.
    pub fn accepting(&self, on: bool) {
        self.set(|s| s.accepting = on);
    }

    /// Stop waiting for the computer; whether it was being waited for.
    pub fn cancel(&self) -> bool {
        let mut accepting = false;
        self.set(|s| {
            s.cancelled = true;
            accepting = s.accepting;
        });
        accepting
    }

    pub fn cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// Wait until the function is configured. While the installer waits
    /// for the computer, that may take long, and cancelling ends it; once
    /// a transfer runs, the function going away means the cable came out.
    fn ready(&self) -> io::Result<()> {
        let mut s = self.lock();
        loop {
            if s.accepting && s.cancelled {
                return Err(io::Error::from(ErrorKind::Interrupted));
            }
            if s.enabled {
                return Ok(());
            }
            if !s.accepting {
                return Err(io::Error::from(ErrorKind::ConnectionAborted));
            }
            s = self.changed.wait(s).expect("the USB state lock is never poisoned");
        }
    }

    /// The function went away before the control thread heard of it: give
    /// it a moment to.
    fn settle(&self) {
        let _ = self.changed.wait_timeout(self.lock(), Duration::from_millis(10));
    }
}

/// The bulk endpoints, which the adb connection runs over. Both are
/// non-blocking, so using one while the function is not configured fails
/// at once instead of sleeping in the kernel, out of reach of cancelling.
pub struct Endpoints {
    out: File,
    inn: File,
    shared: Arc<Shared>,
}

/// The cable came out while a transfer waited.
fn aborted(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::ESHUTDOWN)
}

impl Link for Endpoints {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            self.shared.ready()?;
            match (&self.out).read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.shared.settle(),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if aborted(&e) => return Err(io::Error::from(ErrorKind::ConnectionAborted)),
                Err(e) => return Err(e),
            }
        }
    }

    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            self.shared.ready()?;
            match (&self.inn).write(data) {
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => self.shared.settle(),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if aborted(&e) => return Err(io::Error::from(ErrorKind::ConnectionAborted)),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// The function's control side: the thread that holds ep0 and answers the
/// computer's control requests there.
pub struct Usb {
    stop: Option<OwnedFd>,
    control: Option<JoinHandle<()>>,
    /// What the control thread said when it was done, for stopping it
    /// without waiting on a thread that will not end.
    done: mpsc::Receiver<Result<()>>,
}

impl Usb {
    /// Take USB over from adbd and offer the adb function for sideload;
    /// `shared` is how the endpoints' users are told to stop waiting. If
    /// that fails, the port goes back to what it offers at rest before the
    /// error is returned.
    ///
    /// The 3.4 kernel has one FunctionFS instance and adbd has written into
    /// it. Going to `config=none` only writes enable 0 and stops adbd: the
    /// instance stays bound with adbd's descriptors still in ep0, so writing
    /// ours is refused with EINVAL. The `sideload` handler in
    /// init.recovery.usb.rc rebuilds the instance (enable 0, aliases adb,
    /// functions adb, enable 1) without starting adbd, which leaves a fresh,
    /// empty ep0; this only has to ask for that configuration and wait for
    /// the port to say it is in place.
    pub fn open(shared: Arc<Shared>) -> Result<(Usb, Endpoints)> {
        let taken = switch(SIDELOAD, SWITCH).and_then(|()| Usb::take(shared));
        taken.or_else(|e| {
            set(resting(), SWITCH).with_context(|| format!("after {e:#}"))?;
            Err(e)
        })
    }

    fn take(shared: Arc<Shared>) -> Result<(Usb, Endpoints)> {
        // Nonblocking: the port can be taken away while an answer is owed
        // or asked for, and a blocking read or write there would hold this
        // thread for good — the very hang that kept the page on the
        // installing one and the port away from adb.
        let ep0 = OpenOptions::new().read(true).write(true).custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK).open(EP0).context("open ep0")?;
        (&ep0).write_all(&descriptors()).context("write the USB descriptors")?;
        (&ep0).write_all(&strings()).context("write the USB strings")?;
        let out = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(EP_OUT)
            .context("open the bulk out endpoint")?;
        let inn = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(EP_IN)
            .context("open the bulk in endpoint")?;

        let mut pipe = [0; 2];
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error()).context("make the control thread's stop pipe");
        }
        let (stop_read, stop) = unsafe { (OwnedFd::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };
        let answering = shared.clone();
        let (done, done_rx) = mpsc::channel();
        let control = thread::Builder::new()
            .name("sideload-usb".into())
            .spawn(move || {
                let answered = answer(&ep0, &stop_read, &answering);
                let _ = done.send(answered);
            })
            .context("start the USB control thread")?;
        let usb = Usb { stop: Some(stop), control: Some(control), done: done_rx };

        // The rc's sideload handler rebuilt the function and left the port
        // disabled, so the computer has not seen it yet. With the descriptors
        // in ep0 and the control thread answering, opening the port is what
        // lets it enumerate as a device that has descriptors from the start.
        set_prop("sys.usb.ffs.ready", "1")?;
        fs::write("/sys/class/android_usb/android0/enable", b"1").context("open the port for sideload")?;
        Ok((usb, Endpoints { out, inn, shared }))
    }

    /// Hand USB back to what it offers at rest. Every endpoint closes
    /// first, so adbd finds the function free; the port is back before any
    /// error from the control thread is returned.
    pub fn close(mut self, endpoints: Endpoints) -> Result<()> {
        set("none", SWITCH)?;
        crate::run::mark("the port went quiet");
        drop(endpoints);
        let answered = self.stop_control();
        crate::run::mark("the control thread is out");
        drop(self);
        set(resting(), SWITCH)?;
        crate::run::mark("the port is back");
        answered
    }

    /// Closing the pipe's write end stops the control thread. Its every
    /// wait keeps an eye on the pipe now, so it leaves on its own; still,
    /// a thread that will not stop must not hold the installer — and with
    /// it the whole page and the port — hostage: past this long it is left
    /// to end on its own and the port goes back regardless.
    const STOP_AFTER: Duration = Duration::from_secs(3);

    fn stop_control(&mut self) -> Result<()> {
        drop(self.stop.take());
        match self.control.take() {
            Some(control) => match self.done.recv_timeout(Self::STOP_AFTER) {
                Ok(answered) => {
                    let _ = control.join();
                    answered
                }
                Err(_) => {
                    let _ = skyward_sys::kmsg("install: the USB control thread would not stop; it is left to end on its own");
                    std::mem::forget(control);
                    Ok(())
                }
            },
            None => Ok(()),
        }
    }
}

impl Drop for Usb {
    fn drop(&mut self) {
        let _ = self.stop_control();
    }
}

/// Answer the computer's control requests on ep0 and follow whether the
/// function is configured, until the stop pipe closes. ep0 is nonblocking,
/// and every wait for it keeps an eye on the stop pipe in rounds: a port
/// taken away or a computer gone for good may leave an answer owed that
/// will never be taken, and none of that may hold this thread for good —
/// the installer has the page and the port to hand back.
fn answer(ep0: &File, stop: &OwnedFd, shared: &Shared) -> Result<()> {
    let mut event = [0u8; size_of::<Event>()];
    loop {
        if !ep0_ready(ep0, stop, libc::POLLIN)? {
            return Ok(());
        }
        let n = match { ep0 }.read(&mut event) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).context("read a USB control event"),
        };
        ensure!(n == event.len(), "a USB control event of {n} bytes");
        let ev = Event::read_from_bytes(&event).expect("the buffer is one event");
        match ev.kind {
            ENABLE => shared.set(|s| s.enabled = true),
            DISABLE | UNBIND => shared.set(|s| s.enabled = false),
            SETUP if ev.request_type & DIR_IN != 0 => {
                // Nothing to send: an empty answer acknowledges it.
                loop {
                    if !ep0_ready(ep0, stop, libc::POLLOUT)? {
                        return Ok(());
                    }
                    match { ep0 }.write(&[]) {
                        Ok(_) => break,
                        Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e).context("acknowledge a control request"),
                    }
                }
            }
            SETUP => {
                let mut data = vec![0u8; usize::from(ev.length.get())];
                let mut got = 0;
                while got < data.len() {
                    if !ep0_ready(ep0, stop, libc::POLLIN)? {
                        return Ok(());
                    }
                    match { ep0 }.read(&mut data[got..]) {
                        Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "the control request's data ended early").into()),
                        Ok(n) => got += n,
                        Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e).context("read a control request's data"),
                    }
                }
            }
            BIND | SUSPEND | RESUME => {}
            other => bail!("unknown USB control event {other}"),
        }
    }
}

/// Wait until `ep0` is ready for `events` or the stop pipe says the thread
/// should end, in rounds of 100 ms. False when the stop pipe said so; the
/// rounds are what keeps a port that never answers again from holding the
/// thread once the stop pipe has closed but the thread is in a wait.
fn ep0_ready(ep0: &File, stop: &OwnedFd, events: i16) -> Result<bool> {
    loop {
        let mut fds = [
            libc::pollfd { fd: ep0.as_raw_fd(), events, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, 100) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(e).context("wait for USB control events");
        }
        if fds[1].revents != 0 {
            return Ok(false);
        }
        if fds[0].revents & (events | libc::POLLERR | libc::POLLHUP) != 0 {
            return Ok(true);
        }
    }
}
