//! Watching the config file. A thread waits on a kqueue for the file and its folder to
//! change, reads the file once a save is over, and when its text changed gives what
//! the text holds to a callback. Nothing runs while nothing changes.

use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use super::{Config, ConfigError, parse};

/// Events closer together than this are one save.
const SETTLE: Duration = Duration::from_millis(30);

/// What the file itself is watched for: written, added to, touched, removed, renamed.
const FILE_EVENTS: u32 = libc::NOTE_WRITE
    | libc::NOTE_EXTEND
    | libc::NOTE_ATTRIB
    | libc::NOTE_DELETE
    | libc::NOTE_RENAME
    | libc::NOTE_REVOKE;

/// Watches a config file until it is dropped.
pub struct Watcher {
    /// The end of a pipe the thread watches: closed when the watcher is dropped,
    /// which stops the thread.
    _stop: OwnedFd,
}

impl Watcher {
    /// Watches `path`, whose folder must exist. After each save that changed the
    /// file's text, `changed` gets, on the watcher's own thread, the config the text
    /// holds or why it holds none. A file that is gone is waited for: an editor may
    /// remove it while it saves. What the file holds when this is called is not
    /// reported.
    pub fn start(
        path: &Path,
        changed: impl Fn(Result<Config, ConfigError>) + Send + 'static,
    ) -> io::Result<Watcher> {
        let folder = match path.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder.to_owned(),
            _ => PathBuf::from("."),
        };
        if !folder.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("there is no folder {}", folder.display()),
            ));
        }
        let queue = new_queue()?;
        let (stop_read, stop_write) = pipe()?;
        let folder = open_for_events(&folder)?;
        // A name of the folder added, removed or renamed: the file may be back.
        watch(
            &queue,
            folder.as_raw_fd(),
            libc::EVFILT_VNODE,
            libc::NOTE_WRITE,
        )?;
        watch(&queue, stop_read.as_raw_fd(), libc::EVFILT_READ, 0)?;
        let mut watching = Watching {
            path: path.to_owned(),
            queue,
            _folder: folder,
            file: None,
            stop: stop_read,
            last: fs::read(path).ok(),
        };
        watching.reopen_file();
        thread::Builder::new()
            .name("termy-config".into())
            .spawn(move || watching.run(changed))?;
        Ok(Watcher { _stop: stop_write })
    }
}

/// What the watcher's thread holds.
struct Watching {
    path: PathBuf,
    queue: OwnedFd,
    /// Kept open for its events.
    _folder: OwnedFd,
    file: Option<OwnedFd>,
    stop: OwnedFd,
    /// The file's bytes as they were read last.
    last: Option<Vec<u8>>,
}

/// What a wait on the queue saw.
enum Wait {
    Events,
    Nothing,
    Stop,
    Failed,
}

impl Watching {
    fn run(mut self, changed: impl Fn(Result<Config, ConfigError>)) {
        loop {
            match self.wait(None) {
                Wait::Events => {}
                Wait::Nothing => continue,
                Wait::Stop | Wait::Failed => return,
            }
            // The save is over when nothing more happens for a moment.
            loop {
                match self.wait(Some(SETTLE)) {
                    Wait::Events => {}
                    Wait::Nothing => break,
                    Wait::Stop | Wait::Failed => return,
                }
            }
            // A save may have put another file in its place.
            self.reopen_file();
            match fs::read(&self.path) {
                Ok(bytes) if self.last.as_deref() == Some(&bytes[..]) => {}
                Ok(bytes) => {
                    let report = config_of(&self.path, &bytes);
                    self.last = Some(bytes);
                    changed(report);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => changed(Err(ConfigError {
                    message: format!("cannot read {}: {error}", self.path.display()),
                    line: None,
                    column: None,
                })),
            }
        }
    }

    /// Waits for events: until there are some, or at most `limit`.
    fn wait(&self, limit: Option<Duration>) -> Wait {
        // SAFETY: an array of plain structs, all zeros, for the kernel to fill.
        let mut events: [libc::kevent; 4] = unsafe { std::mem::zeroed() };
        let timeout = limit.map(|limit| libc::timespec {
            tv_sec: limit.as_secs() as libc::time_t,
            tv_nsec: limit.subsec_nanos().into(),
        });
        let timeout = timeout
            .as_ref()
            .map_or(std::ptr::null(), |timeout| timeout as *const libc::timespec);
        // SAFETY: a live queue, no changes, room for four events, and a timeout that
        // is null or points at a live value.
        let count = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                timeout,
            )
        };
        if count < 0 {
            return match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => Wait::Nothing,
                _ => Wait::Failed,
            };
        }
        let stop = usize::try_from(self.stop.as_raw_fd()).unwrap_or(usize::MAX);
        let seen = &events[..usize::try_from(count).unwrap_or(0)];
        if seen.iter().any(|event| event.ident == stop) {
            Wait::Stop
        } else if seen.is_empty() {
            Wait::Nothing
        } else {
            Wait::Events
        }
    }

    /// Watches what is at the path now, if anything.
    fn reopen_file(&mut self) {
        // Closing the old one ends its events.
        self.file = None;
        if let Ok(file) = open_for_events(&self.path) {
            if watch(
                &self.queue,
                file.as_raw_fd(),
                libc::EVFILT_VNODE,
                FILE_EVENTS,
            )
            .is_ok()
            {
                self.file = Some(file);
            }
        }
    }
}

/// The config a file's bytes hold.
fn config_of(path: &Path, bytes: &[u8]) -> Result<Config, ConfigError> {
    match std::str::from_utf8(bytes) {
        Ok(text) => parse(text),
        Err(_) => Err(ConfigError {
            message: format!("{} is not UTF-8 text", path.display()),
            line: None,
            column: None,
        }),
    }
}

fn new_queue() -> io::Result<OwnedFd> {
    // SAFETY: makes a queue, or fails.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor that was just made, and is ours alone.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    close_on_exec(queue.as_raw_fd());
    Ok(queue)
}

/// A pipe's two ends: the one read from, and the one written to.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends: [RawFd; 2] = [-1; 2];
    // SAFETY: room for the two descriptors the call makes.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: descriptors that were just made, and are ours alone.
    let ends = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    close_on_exec(ends.0.as_raw_fd());
    close_on_exec(ends.1.as_raw_fd());
    Ok(ends)
}

fn close_on_exec(fd: RawFd) {
    // SAFETY: sets a flag of a live descriptor.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
}

/// A descriptor of a file or folder that is only for its events.
fn open_for_events(path: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: a path that ends in a nul, and flags of `open`.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor that was just made, and is ours alone.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Asks `queue` for the events `filter` and `flags` name on `fd`, each told once.
fn watch(queue: &OwnedFd, fd: RawFd, filter: i16, flags: u32) -> io::Result<()> {
    let change = libc::kevent {
        ident: usize::try_from(fd).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
        filter,
        flags: libc::EV_ADD | libc::EV_CLEAR,
        fflags: flags,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one change from a live value, and no events asked for back.
    let done = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if done < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
