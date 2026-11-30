//! The MTP function over the kernel's own f_mtp gadget, the one the stock
//! system and TWRP serve on this phone: the kernel answers the computer's
//! descriptor and driver-binding queries itself (the Microsoft OS
//! descriptors that give Windows its MTP driver, which FunctionFS on a 3.4
//! kernel cannot carry), so nothing is written to the device by hand. The
//! computer's commands and the phone's data move over plain reads and
//! writes; whole files move through the kernel's own ioctls, which pack the
//! bus's requests and end data phases where MTP asks.

use crate::codes::container;
use crate::dataset::{self, Header, HEADER};
use crate::usb::{Halt, Next};
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use zerocopy::Immutable;
use zerocopy::IntoBytes;

/// The kernel's MTP gadget, served whatever the port offers at the moment.
const DEVICE: &str = "/dev/mtp_usb";

/// How much one read asks for at most: the kernel queues its own requests
/// this big, and a read asking for more comes back EINVAL.
const CHUNK: usize = 16384;

/// How much one command fills; one is a single short packet.
const COMMAND_MAX: usize = 512;

// From linux/usb/f_mtp.h.
/// A file's range to move: the kernel reads it or writes it itself, packing
/// the bus's requests and ending a data phase where MTP asks.
#[derive(IntoBytes, Immutable)]
#[repr(C)]
struct FileRange {
    fd: i32,
    before_offset: [u8; 4],
    offset: i64,
    length: i64,
    command: u16,
    before_id: [u8; 2],
    transaction_id: u32,
}

const _: () = assert!(size_of::<FileRange>() == 32);

/// An event for the computer, which the kernel puts on the interrupt
/// endpoint when it comes for it.
#[repr(C)]
struct Event {
    length: usize,
    data: *const u8,
}

const _: () = assert!(size_of::<Event>() == 8);

/// `kernel ioctl number = direction << 30 | size << 16 | type << 8 | number`
const fn iow(nr: u32, size: u32) -> libc::c_ulong {
    (1 << 30) | (size << 16) | (0x4d << 8) | nr
}

const MTP_SEND_EVENT: libc::c_ulong = iow(3, 8);
const MTP_SEND_FILE_WITH_HEADER: libc::c_ulong = iow(4, 32);

/// The signal that brings a thread out of a kernel call it would otherwise
/// wait in for as long as the computer keeps quiet: the kernel's waits are
/// interruptible, so a signal that does nothing itself ends the wait with
/// EINTR, which the thread takes as `stop` saying so.
const SIG_WAKE: i32 = libc::SIGUSR2;

extern "C" fn heard(_: i32) {}

static SIGNALLED: Once = Once::new();

fn hear_signal() {
    SIGNALLED.call_once(|| unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = heard as usize;
        libc::sigaction(SIG_WAKE, &action, std::ptr::null_mut());
    });
}

/// Wake the thread `tid` out of whatever kernel call it waits in.
pub fn wake_tid(tid: i32) {
    unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), tid, SIG_WAKE) };
}

/// Whether the interrupt that ended a kernel call was the phone stopping
/// the port's work: otherwise a stray interrupt starts the call again.
fn interrupted(e: &io::Error, stop: &AtomicBool) -> bool {
    e.kind() == ErrorKind::Interrupted && stop.load(Ordering::Relaxed)
}

/// Why a kernel call came back, read as MTP sees it.
fn halt(e: io::Error) -> Halt {
    match e.raw_os_error() {
        Some(libc::ECANCELED) => Halt::Cancelled,
        Some(libc::EIO | libc::ENODEV | libc::ESHUTDOWN | libc::EPIPE) => Halt::Disconnected,
        _ => Halt::Failed(e),
    }
}

/// What the port is: the gadget's device, and the one command read that
/// stays waiting on the kernel while the phone attends to something else.
pub struct Port {
    mtp: File,
    /// Readable while the phone has something to ask of the function.
    wake: RawFd,
    /// Whether the phone's stopping ends the port's kernel calls.
    stop: Arc<AtomicBool>,
    /// The thread of this port, whose number the phone's stop wakes.
    tid: Arc<AtomicI32>,
    /// Whether the computer has the function configured, as far as the port
    /// knows: once believed, believed until a kernel call says otherwise.
    enabled: bool,
    /// The command read waiting on the kernel.
    reading: Option<InFlight>,
}

/// A read of a command left on the kernel, on a thread of its own.
struct InFlight {
    done: OwnedFd,
    /// What came: the bytes, or why the read ended other than by bytes.
    result: Arc<Mutex<Option<io::Result<Vec<u8>>>>>,
    /// The reading thread, woken out of the kernel when given up.
    reads: Option<Reads>,
}

/// A reading thread, with its number for waking it.
struct Reads {
    tid: Arc<AtomicI32>,
    thread: Option<thread::JoinHandle<()>>,
}

impl InFlight {
    /// Read one command from the kernel, on a thread of its own, so the
    /// phone can ask things of the port while the kernel has the read.
    fn start(fd: RawFd, stop: Arc<AtomicBool>) -> io::Result<InFlight> {
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let done = unsafe { OwnedFd::from_raw_fd(raw) };
        let result = Arc::new(Mutex::new(None));
        let tid = Arc::new(AtomicI32::new(0));
        let (put, told, own) = (result.clone(), done.as_raw_fd(), tid.clone());
        let thread = thread::Builder::new().name("mtp-rx".into()).spawn(move || {
            own.store(unsafe { libc::syscall(libc::SYS_gettid) as i32 }, Ordering::Relaxed);
            let mut buf = [0u8; COMMAND_MAX];
            let came = loop {
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), COMMAND_MAX) };
                if n >= 0 {
                    break Ok(buf[..n as usize].to_vec());
                }
                let e = io::Error::last_os_error();
                if e.kind() == ErrorKind::Interrupted {
                    if stop.load(Ordering::Relaxed) {
                        break Err(e);
                    }
                    continue;
                }
                break Err(e);
            };
            *put.lock().unwrap_or_else(|e| e.into_inner()) = Some(came);
            let one = 1u64;
            unsafe { libc::write(told, (&one as *const u64).cast(), 8) };
        })?;
        Ok(InFlight { done, result, reads: Some(Reads { tid, thread: Some(thread) }) })
    }

    /// Wait until the read ended: what came, or what the phone asked
    /// meanwhile. The read stays in flight when the phone asked.
    fn wait(&mut self, phone: RawFd, also: Option<RawFd>) -> Result<Outcome, Halt> {
        loop {
            if let Some(came) = self.result.lock().unwrap_or_else(|e| e.into_inner()).take() {
                if let Some(mut reads) = self.reads.take() {
                    if let Some(thread) = reads.thread.take() {
                        let _ = thread.join();
                    }
                }
                return Ok(Outcome::Came(came));
            }
            let mut fds = [
                libc::pollfd { fd: self.done.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: phone, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: also.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
            ];
            if unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != ErrorKind::Interrupted {
                    return Err(e.into());
                }
            }
            if fds[1].revents != 0 {
                return Ok(Outcome::Asked);
            }
            if fds[2].revents != 0 {
                return Ok(Outcome::Changed);
            }
        }
    }

    /// The read still waits on the kernel; wake it out with the phone's
    /// signal, so the port goes without leaving a thread behind.
    fn give_up(&mut self) {
        if let Some(mut reads) = self.reads.take() {
            let tid = reads.tid.load(Ordering::Relaxed);
            if tid > 0 {
                wake_tid(tid);
            }
            if let Some(thread) = reads.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

enum Outcome {
    /// The read ended: what came, or why.
    Came(io::Result<Vec<u8>>),
    /// The phone has something to ask of the thread.
    Asked,
    /// The watched folders changed.
    Changed,
}

impl Port {
    /// Open the kernel's MTP gadget; `wake` is what the phone wakes the
    /// port's thread with, and `stop` says when its kernel calls should end
    /// rather than wait on. `tid` hears the number of the thread serving,
    /// whose kernel calls the phone's stop wakes.
    pub fn open(wake: RawFd, stop: Arc<AtomicBool>, tid: Arc<AtomicI32>) -> Result<Port> {
        hear_signal();
        let mtp = OpenOptions::new().read(true).write(true).open(DEVICE).with_context(|| format!("open {DEVICE}"))?;
        tid.store(unsafe { libc::syscall(libc::SYS_gettid) as i32 }, Ordering::Relaxed);
        Ok(Port { mtp, wake, stop, tid, enabled: false, reading: None })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Take back the belief that the computer has the function configured:
    /// a kernel call that fails at once says otherwise.
    pub fn forget_enabled(&mut self) {
        self.enabled = false;
    }

    /// There is nothing to wait for here that the kernel does not wait for
    /// itself: its reads sleep until the computer configures the function
    /// and speaks. Whether the phone has something to ask right now.
    pub fn wait_enabled(&mut self) -> Result<bool> {
        let mut fds = [libc::pollfd { fd: self.wake, events: libc::POLLIN, revents: 0 }];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) };
        if ready > 0 && fds[0].revents != 0 {
            return Ok(false);
        }
        self.enabled = true;
        Ok(true)
    }

    /// The next command, or what came before it: the phone waking the
    /// thread, or the watched folders changing. The read stays in flight
    /// for the next call; a cancel while no transaction is under way is
    /// passed over, and the phone's stop ends the port's work.
    pub fn command(&mut self, watch: Option<RawFd>) -> Result<Next, Halt> {
        loop {
            if self.reading.is_none() {
                self.reading =
                    Some(InFlight::start(self.mtp.as_raw_fd(), self.stop.clone()).map_err(Halt::Failed)?);
            }
            match self.reading.as_mut().expect("the command read was just set").wait(self.wake, watch)? {
                Outcome::Asked => return Ok(Next::Woken),
                Outcome::Changed => return Ok(Next::Changed),
                Outcome::Came(came) => {
                    self.reading = None;
                    match came {
                        Ok(bytes) if !bytes.is_empty() => return Ok(Next::Command(bytes)),
                        Ok(_) => continue,
                        Err(e) if interrupted(&e, &self.stop) => return Err(Halt::Stopped),
                        Err(e) if e.raw_os_error() == Some(libc::ECANCELED) => continue,
                        Err(e) => return Err(halt(e)),
                    }
                }
            }
        }
    }

    /// A data phase, or any whole write, with `bytes`: the kernel takes all
    /// of what one write asks for, packs the bus's requests, and ends the
    /// phase with a packet of nothing where the whole fills its last
    /// packet, as MTP asks.
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Halt> {
        let fd = self.mtp.as_raw_fd();
        let mut left = bytes;
        loop {
            if left.is_empty() {
                return Ok(());
            }
            let n = unsafe { libc::write(fd, left.as_ptr().cast(), left.len()) };
            if n > 0 {
                left = &left[n as usize..];
                continue;
            }
            if n == 0 {
                return Err(Halt::Failed(io::Error::new(ErrorKind::WriteZero, "the kernel took no bytes")));
            }
            let e = io::Error::last_os_error();
            if interrupted(&e, &self.stop) {
                return Err(Halt::Stopped);
            }
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(halt(e));
        }
    }

    /// A data phase with `payload`.
    pub fn send_data(&mut self, code: u16, transaction: u32, payload: &[u8], _stop: &mut dyn FnMut() -> bool) -> Result<(), Halt> {
        let mut bytes = dataset::data_header(code, transaction, payload.len() as u64).to_vec();
        bytes.extend_from_slice(payload);
        self.write_all(&bytes)
    }

    /// A response, which fits in a packet.
    pub fn send_response(&mut self, code: u16, transaction: u32, params: &[u32], _stop: &mut dyn FnMut() -> bool) -> Result<(), Halt> {
        let bytes = dataset::short(container::RESPONSE, code, transaction, params);
        self.write_all(&bytes)
    }

    /// A data phase with `length` bytes of `file` from `offset`: the kernel
    /// reads the file itself, puts the phase's header in front of the first
    /// packet, packs the bus's requests and ends the phase where MTP asks.
    #[allow(clippy::too_many_arguments)]
    pub fn send_file(&mut self, code: u16, transaction: u32, file: &File, offset: u64, length: u64, _stop: &mut dyn FnMut() -> bool) -> Result<(), Halt> {
        let range = FileRange {
            fd: file.as_raw_fd(),
            before_offset: [0; 4],
            offset: offset as i64,
            length: length as i64,
            command: code,
            before_id: [0; 2],
            transaction_id: transaction,
        };
        let fd = self.mtp.as_raw_fd();
        loop {
            let went = unsafe {
                libc::ioctl(fd, MTP_SEND_FILE_WITH_HEADER as _, &range as *const FileRange as *const libc::c_void)
            };
            if went >= 0 {
                return Ok(());
            }
            let e = io::Error::last_os_error();
            if interrupted(&e, &self.stop) {
                return Err(Halt::Stopped);
            }
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(halt(e));
        }
    }

    /// Read a data phase from the computer: its header, then the payload,
    /// handed to `sink` piece by piece. It ends once it is as long as the
    /// header says, or the computer's bursts stop short of a whole one;
    /// once `sink` fails, the rest is read and dropped, and its error
    /// comes back with what was taken.
    pub fn receive(
        &mut self,
        _stop: &mut dyn FnMut() -> bool,
        unbounded: bool,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<(Header, u64, Option<io::Error>), Halt> {
        // One read takes in one burst of the computer's: a whole transfer
        // the size the kernel queues, or the short one the phase ends
        // with. Asking for less than the whole would drop what came past
        // the ask, so every read asks as much as the kernel queues.
        let mut piece = vec![0u8; CHUNK];
        let mut first = self.pull(&mut piece)?;
        let Some(header) = Header::read(&piece[..first]).filter(|h| h.kind == container::DATA) else {
            return Err(Halt::Aborted(io::Error::new(
                ErrorKind::InvalidData,
                format!("{first} bytes came where a data phase starts"),
            )));
        };
        // How much payload the header still owes. A burst short of a whole
        // transfer is the computer ending the phase, so a dataset that
        // came whole in the header's own burst stops right here.
        let mut left =
            (!unbounded && header.length != u32::MAX).then(|| u64::from(header.length).saturating_sub(HEADER as u64));
        let mut over = first < CHUNK;
        let (mut taken, mut failed) = (0u64, None);
        let mut from = HEADER;
        loop {
            // The burst's payload, capped at what the header announced:
            // what came past it is the computer speaking past its own
            // length, and is dropped.
            let burst = first - from;
            let owe = left.unwrap_or(u64::MAX).min(usize::MAX as u64) as usize;
            let give = burst.min(owe);
            if failed.is_none() && give > 0 {
                match sink(&piece[from..from + give]) {
                    Ok(()) => taken += give as u64,
                    Err(e) => failed = Some(e),
                }
            }
            from += give;
            if let Some(l) = &mut left {
                *l -= give as u64;
            }
            // Done when the header's length is paid, when the burst held
            // more than the phase asked, or when the computer ended it.
            let paid = left.is_none_or(|l| l == 0);
            if paid || give < burst || (over && left.is_some_and(|l| l > 0)) {
                return Ok((header, taken, failed));
            }
            first = self.pull(&mut piece)?;
            from = 0;
            over = first < CHUNK;
            if first == 0 {
                return Ok((header, taken, failed));
            }
        }
    }

    /// One burst from the computer: what one kernel read brings, asked for
    /// as much as the kernel queues, since a smaller ask drops what came
    /// past it. A burst short of the whole is the computer ending the
    /// phase; a packet of nothing the kernel keeps to itself.
    fn pull(&mut self, piece: &mut [u8]) -> Result<usize, Halt> {
        let fd = self.mtp.as_raw_fd();
        loop {
            let n = unsafe { libc::read(fd, piece.as_mut_ptr().cast(), piece.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = io::Error::last_os_error();
            if interrupted(&e, &self.stop) {
                return Err(Halt::Stopped);
            }
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(halt(e));
        }
    }

    /// Tell the computer `code` about `param`, once it comes for events.
    pub fn event(&mut self, code: u16, transaction: u32, param: u32) -> io::Result<()> {
        let bytes = dataset::short(container::EVENT, code, transaction, &[param]);
        let event = Event { length: bytes.len(), data: bytes.as_ptr() };
        let went = unsafe {
            libc::ioctl(self.mtp.as_raw_fd(), MTP_SEND_EVENT as _, &event as *const Event as *const libc::c_void)
        };
        // An event the computer was not there for is no loss worth ending
        // the session over.
        if went < 0 {
            let e = io::Error::last_os_error();
            if !matches!(
                e.raw_os_error(),
                Some(libc::ENODEV | libc::ESHUTDOWN | libc::EPIPE | libc::ETIME)
            ) {
                return Err(e);
            }
        }
        Ok(())
    }

    /// The connection ended: nothing is held by this port that a kernel
    /// call does not end by itself.
    pub fn disconnected(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Port {
    /// Wake the read still waiting on the kernel, so the port goes without
    /// leaving a thread behind.
    fn drop(&mut self) {
        if let Some(mut reading) = self.reading.take() {
            reading.give_up();
        }
    }
}
