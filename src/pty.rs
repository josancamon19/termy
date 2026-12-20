//! The pseudo-terminal: starting a program on one, sizing it, and writing to it.
//!
//! Reading is not here: the session owns the read loop because it feeds the terminal
//! engine. This module hands out the master descriptor and a [`PtyWriter`].
//!
//! Whoever holds the master must keep reading it until end-of-file, and must not wait
//! for the program to exit before it has. On macOS a program cannot finish exiting
//! while its terminal still holds output nobody has read. It stays half exited: for
//! 0.6 s at best, and for as long as the output stays unread once anything in its
//! session has opened `/dev/tty` (shells do as they start) or while another process
//! still has the terminal open. Closing the master lets it go as well.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::{ptr, thread};

/// The terminal's size as the kernel reports it to programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
    /// Pixel size of one cell; programs that draw images ask for it.
    pub cell_width: u16,
    pub cell_height: u16,
}

/// What to run on a new terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnOptions {
    pub program: String,
    pub args: Vec<String>,
    /// Where the program starts. `None` keeps this process's directory; a directory that
    /// no longer exists falls back to the home directory.
    pub cwd: Option<PathBuf>,
    /// Variables added to (or replacing) the inherited environment.
    pub env: Vec<(String, String)>,
    /// Inherited variables to drop. A trailing `*` matches every name with that prefix.
    pub unset: Vec<String>,
    pub size: PtySize,
}

/// Held while a program is being started, so that programs are started one at a time,
/// and while a descriptor is made that cannot be close-on-exec from the start.
///
/// Between `fork` and `exec` a child holds a copy of every descriptor this process has
/// open, close-on-exec or not. One that is not close-on-exec yet at that moment stays
/// with the child for good: see [`pipe`]. One that is goes at `exec`; until then two
/// programs started at once hold each other's terminals, which was seen to keep a
/// program that exits straight away half exited for another 0.6 s.
static STARTING: Mutex<()> = Mutex::new(());

/// A program running on a pseudo-terminal.
#[derive(Debug)]
pub struct Pty {
    /// Our end: reads give the program's output, writes are its input.
    pub master: Arc<OwnedFd>,
    pub child: Child,
}

impl Pty {
    /// Opens a terminal of the given size and starts the program on it, as the leader of
    /// a new session with that terminal as its controlling terminal.
    pub fn spawn(options: &SpawnOptions) -> io::Result<Pty> {
        let _one_at_a_time = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        let (master, slave) = open_pty(options.size)?;

        let parent = std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        });

        let mut command = Command::new(&options.program);
        command
            .args(&options.args)
            .env_clear()
            .envs(child_env_with(
                parent,
                system_locale,
                &options.unset,
                &options.env,
            ))
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        if let Some(directory) = working_directory(options.cwd.as_deref()) {
            command.current_dir(directory);
        }

        // Runs in the child between fork and exec, after the terminal has become its
        // standard input. Only async-signal-safe calls are allowed here.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::c_ulong::from(libc::TIOCSCTTY), 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                // Dispositions survive exec; a program must not start with these ignored
                // just because this process, or whatever launched it, ignored them.
                for signal in [
                    libc::SIGCHLD,
                    libc::SIGHUP,
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTERM,
                    libc::SIGALRM,
                ] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }

        finish_notification_setup();
        keep_descriptors_from_children();
        let child = command.spawn().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot start {}: {error}", options.program),
            )
        })?;
        // `command` still holds our copies of the slave end. They must close now: the
        // master only reports end-of-file once nothing has the slave open.
        drop(command);

        Ok(Pty {
            master: Arc::new(master),
            child,
        })
    }
}

/// Marks every descriptor of this process from 3 up close-on-exec, so that the
/// program started next gets none of them: AppKit, Metal and other libraries leave
/// some without the flag, and a forked child keeps whatever has none. Descriptors are
/// listed with the kernel rather than tried one by one up to the limit.
fn keep_descriptors_from_children() {
    let one = std::mem::size_of::<libc::proc_fdinfo>();
    // SAFETY: getpid cannot fail.
    let pid = unsafe { libc::getpid() };
    // SAFETY: with no buffer, the call says how many bytes the list takes.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    let Ok(needed) = usize::try_from(needed) else {
        return;
    };
    // Room for some opened meanwhile.
    let room = needed / one + 16;
    let mut listed: Vec<libc::proc_fdinfo> = Vec::with_capacity(room);
    let Ok(bytes) = c_int::try_from(room * one) else {
        return;
    };
    // SAFETY: the buffer has room for `bytes` bytes, and the kernel fills at most that.
    let filled = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            listed.as_mut_ptr().cast(),
            bytes,
        )
    };
    let Ok(filled) = usize::try_from(filled) else {
        return;
    };
    // SAFETY: the kernel filled this many whole entries.
    unsafe { listed.set_len((filled / one).min(room)) };
    for fd in listed.iter().map(|info| info.proc_fd).filter(|&fd| fd >= 3) {
        // SAFETY: reads and sets the flags of a descriptor; one closed meanwhile only
        // fails.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags != -1 && flags & libc::FD_CLOEXEC == 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
}

unsafe extern "C" {
    /// From `<notify.h>`.
    fn notify_is_valid_token(token: c_int) -> bool;
}

/// Makes sure the one-time setup of macOS's notification library is complete, which it
/// must be before this process forks.
///
/// The child side of `fork` uses that library's state. If another thread is in the
/// middle of creating it (through its first `localtime`, `getpwuid` or CoreFoundation
/// call, say), the child finds a setup owned by a thread it does not have and is
/// killed before it can run the program. Asking the library anything makes this thread
/// wait for a setup in progress, or do it itself.
fn finish_notification_setup() {
    unsafe { notify_is_valid_token(0) };
}

/// Opens a master/slave pair with the given size and UTF-8 input editing.
fn open_pty(size: PtySize) -> io::Result<(OwnedFd, OwnedFd)> {
    // Both ends are close-on-exec from the moment they exist. Setting the flag afterwards
    // leaves a window in which a child started by another thread inherits them, and a
    // stray copy of the slave keeps this terminal open after its own program has exited.
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    let (master, name) = open_master(flags, slave_node_exists)?;

    let prepared = unsafe {
        libc::grantpt(master.as_raw_fd()) == 0 && libc::unlockpt(master.as_raw_fd()) == 0
    };
    if !prepared {
        return Err(io::Error::last_os_error());
    }
    let slave = unsafe { libc::open(name.as_ptr(), flags) };
    if slave == -1 {
        return Err(io::Error::last_os_error());
    }
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };

    resize(master.as_fd(), size)?;

    // Tell the line editor in the kernel that input is UTF-8, so that erasing a character
    // in cooked mode removes all of its bytes.
    unsafe {
        let mut termios = MaybeUninit::<libc::termios>::uninit();
        if libc::tcgetattr(slave.as_raw_fd(), termios.as_mut_ptr()) == 0 {
            let mut termios = termios.assume_init();
            termios.c_iflag |= libc::IUTF8;
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios);
        }
    }

    Ok((master, slave))
}

/// Opens a master whose slave has a device node, and gives the slave's path.
///
/// macOS can hand out a master without one: when the terminal that last had the same
/// number is being torn down at that very moment, its node is still in the way and the
/// new one is not created. `grantpt` on such a master never returns (the kernel
/// restarts the request for ever), so the node is looked for first. A master without
/// one is set aside, still open so that the next one gets another number.
fn open_master(
    flags: c_int,
    has_slave_node: impl Fn(&CStr) -> bool,
) -> io::Result<(OwnedFd, CString)> {
    let mut set_aside = Vec::new();
    for _ in 0..8 {
        let master = unsafe { libc::posix_openpt(flags) };
        if master == -1 {
            return Err(io::Error::last_os_error());
        }
        let master = unsafe { OwnedFd::from_raw_fd(master) };

        let mut name = [0 as c_char; 128];
        let named = unsafe {
            libc::ioctl(
                master.as_raw_fd(),
                libc::c_ulong::from(libc::TIOCPTYGNAME),
                name.as_mut_ptr(),
            )
        };
        if named == -1 {
            return Err(io::Error::last_os_error());
        }
        let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_owned();

        if has_slave_node(&name) {
            return Ok((master, name));
        }
        log::warn!("terminal {name:?} has no device node; opening another");
        set_aside.push(master);
    }
    Err(io::Error::other(
        "cannot create a terminal: its device node is missing",
    ))
}

/// Whether the slave's device node is there.
fn slave_node_exists(name: &CStr) -> bool {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    unsafe { libc::stat(name.as_ptr(), stat.as_mut_ptr()) == 0 }
}

/// Tells the kernel, and through it the program, the terminal's new size.
pub fn resize(master: BorrowedFd<'_>, size: PtySize) -> io::Result<()> {
    let winsize = libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: size.cols.saturating_mul(size.cell_width),
        ws_ypixel: size.rows.saturating_mul(size.cell_height),
    };
    if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &winsize) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A pipe whose two ends are close-on-exec: the end to read from, then the end to write to.
///
/// macOS cannot make one in a single step, so this takes its turn with program starts:
/// a program started between the two steps would inherit both ends for good.
pub fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let _one_at_a_time = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut ends: [c_int; 2] = [-1; 2];
    if unsafe { libc::pipe(ends.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let ends = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    for end in [&ends.0, &ends.1] {
        if unsafe { libc::fcntl(end.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(ends)
}

/// Sends SIGHUP to the program and everything else in its process group: what a
/// terminal does when its window closes.
pub fn hangup(pid: u32) {
    // 0 and 1 would address our own group and every process we may signal.
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        if pid > 1 {
            unsafe { libc::kill(-pid, libc::SIGHUP) };
        }
    }
}

/// The exit code a shell would report: the code itself, or 128 plus the signal number.
pub fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(-1)
}

/// Builds the environment for a program started in the terminal.
///
/// Starts from `parent`, drops `unset` and whatever identifies another terminal emulator
/// this process may have been started from, announces Termy, makes sure there is a UTF-8
/// locale (`locale` is a name such as `"es_ES"`; `en_US` when `None`), and applies
/// `extra` last. The result is sorted by name.
pub fn child_env(
    parent: impl IntoIterator<Item = (String, String)>,
    locale: Option<&str>,
    unset: &[String],
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    child_env_with(parent, || locale.map(str::to_owned), unset, extra)
}

/// [`child_env`], asking for the locale only when it is needed: finding it out is the
/// slow part of starting a program.
fn child_env_with(
    parent: impl IntoIterator<Item = (String, String)>,
    locale: impl FnOnce() -> Option<String>,
    unset: &[String],
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = parent
        .into_iter()
        .filter(|(name, _)| !identifies_another_terminal(name) && !matches_any(name, unset))
        .collect();

    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert("TERM_PROGRAM".into(), "termy".into());
    env.insert(
        "TERM_PROGRAM_VERSION".into(),
        env!("CARGO_PKG_VERSION").into(),
    );

    // Programs decide how to treat non-ASCII text from the locale. An app started from
    // the Dock has none, and without one a shell assumes plain ASCII.
    if !has_locale(
        env.iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    ) {
        let locale = locale().unwrap_or_else(|| "en_US".into());
        env.insert("LANG".into(), format!("{locale}.UTF-8"));
    }

    for (name, value) in extra {
        env.insert(name.clone(), value.clone());
    }
    env.into_iter().collect()
}

fn has_locale<'a>(mut env: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    env.any(|(name, value)| matches!(name, "LANG" | "LC_ALL" | "LC_CTYPE") && !value.is_empty())
}

fn identifies_another_terminal(name: &str) -> bool {
    const NAMES: [&str; 9] = [
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "TERM_SESSION_ID",
        "LC_TERMINAL",
        "LC_TERMINAL_VERSION",
        "VTE_VERSION",
        "COLORFGBG",
        "STY",
        // Set by macOS to the app a process tree was launched from; when Termy is run
        // from another terminal's shell it names that terminal.
        "__CFBundleIdentifier",
    ];
    const PREFIXES: [&str; 7] = [
        "ITERM_",
        "KITTY_",
        "GHOSTTY_",
        "WEZTERM_",
        "ALACRITTY_",
        "TMUX",
        "ZELLIJ",
    ];
    NAMES.contains(&name) || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn matches_any(name: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == pattern,
        })
}

/// The directory to start in: `cwd` if it exists, else the home directory if `cwd` was
/// given but is gone, else `None` (inherit).
fn working_directory(cwd: Option<&Path>) -> Option<PathBuf> {
    let cwd = cwd?;
    if cwd.is_dir() {
        return Some(cwd.to_owned());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    home.is_dir().then_some(home)
}

/// The user's shell: `$SHELL`, else the account's shell, else `/bin/zsh`.
pub fn login_shell() -> String {
    login_shell_from(
        std::env::var("SHELL").ok().as_deref(),
        account_shell().as_deref(),
    )
}

fn login_shell_from(shell_variable: Option<&str>, account_shell: Option<&str>) -> String {
    [shell_variable, account_shell]
        .into_iter()
        .flatten()
        .find(|shell| !shell.is_empty())
        .unwrap_or("/bin/zsh")
        .to_owned()
}

/// The shell recorded for the current user in the account database.
fn account_shell() -> Option<String> {
    let mut entry = MaybeUninit::<libc::passwd>::uninit();
    let mut strings = [0 as c_char; 1024];
    let mut found = ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            entry.as_mut_ptr(),
            strings.as_mut_ptr(),
            strings.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() {
        return None;
    }
    let shell = unsafe { CStr::from_ptr((*found).pw_shell) };
    Some(shell.to_str().ok()?.to_owned())
}

/// The system's language and region as a locale name such as `"es_ES"`, when this
/// system has a UTF-8 locale of that name. Looked up once.
pub fn system_locale() -> Option<String> {
    static LOCALE: OnceLock<Option<String>> = OnceLock::new();
    LOCALE
        .get_or_init(|| {
            let locale = posix_locale(&system_locale_identifier()?)?;
            locale_exists(&locale).then_some(locale)
        })
        .clone()
}

/// Turns an identifier such as `en-GB`, `zh-Hans_CN` or `es_ES@rg=eszzzz` into
/// `language_REGION`.
fn posix_locale(identifier: &str) -> Option<String> {
    let mut parts = identifier.split('@').next()?.split(['_', '-']);
    let language = parts.next()?;
    let region = parts.next_back()?;
    let language_ok =
        (2..=3).contains(&language.len()) && language.bytes().all(|byte| byte.is_ascii_lowercase());
    let region_ok = region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_uppercase());
    (language_ok && region_ok).then(|| format!("{language}_{region}"))
}

/// Whether `<locale>.UTF-8` can be loaded on this system.
fn locale_exists(locale: &str) -> bool {
    let Ok(name) = CString::new(format!("{locale}.UTF-8")) else {
        return false;
    };
    unsafe {
        let loaded = libc::newlocale(libc::LC_ALL_MASK, name.as_ptr(), ptr::null_mut());
        if loaded.is_null() {
            return false;
        }
        libc::freelocale(loaded);
    }
    true
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFLocaleCopyCurrent() -> *const c_void;
    fn CFLocaleGetIdentifier(locale: *const c_void) -> *const c_void;
    fn CFStringGetCString(
        string: *const c_void,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFRelease(object: *const c_void);
}

/// The identifier of the locale chosen in System Settings, for example `en_US`.
fn system_locale_identifier() -> Option<String> {
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    let mut buffer = [0 as c_char; 128];
    let copied = unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let identifier = CFLocaleGetIdentifier(locale);
        let copied = !identifier.is_null()
            && CFStringGetCString(identifier, buffer.as_mut_ptr(), buffer.len() as isize, UTF8)
                != 0;
        CFRelease(locale);
        copied
    };
    if !copied {
        return None;
    }
    let identifier = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    Some(identifier.to_str().ok()?.to_owned())
}

/// Once this many bytes of answers wait for the program to read them, further answers
/// are dropped. A megabyte is far more than any program is ever owed; a program that
/// keeps asking and never reads would otherwise fill memory with its answers.
pub const MAX_PENDING_ANSWERS: usize = 1024 * 1024;

/// Keep the PTY threads that deliver interactive input and output in the
/// same user-initiated class even when the UI is coalescing redraws.
pub(crate) fn interactive_io() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: c_int) -> c_int;
    }
    // SAFETY: Darwin sys/qos.h defines USER_INITIATED as 0x19. This only
    // requests the default priority in that class for the calling thread.
    // A denied request leaves the thread on the inherited schedule.
    unsafe { pthread_set_qos_class_self_np(0x19, 0) };
}

/// Queues bytes for the program's input. Cheap to clone; every clone feeds the same queue.
///
/// Writing happens on a dedicated thread, so a program that has stopped reading can
/// never stall the caller.
#[derive(Debug, Clone)]
pub struct PtyWriter {
    queue: mpsc::Sender<Queued>,
    answers: Arc<Answers>,
}

/// Something to write to the terminal.
#[derive(Debug)]
struct Queued {
    bytes: Cow<'static, [u8]>,
    /// It was queued with [`PtyWriter::answer`] and counts towards the limit.
    answer: bool,
}

/// The answers on their way to the program.
#[derive(Debug, Default)]
struct Answers {
    /// Bytes queued and not yet written.
    pending: AtomicUsize,
    /// An answer has been dropped; said once in the log.
    dropped: AtomicBool,
}

impl PtyWriter {
    pub fn new(master: Arc<OwnedFd>) -> PtyWriter {
        let (queue, pending) = mpsc::channel::<Queued>();
        let answers = Arc::new(Answers::default());
        let written = answers.clone();
        // Ends when every `PtyWriter` is gone or the terminal stops accepting input
        // (its program has exited). Queued bytes are then dropped, as are later writes.
        let spawned = thread::Builder::new()
            .name("termy-writer".into())
            .spawn(move || {
                interactive_io();
                for Queued { bytes, answer } in pending {
                    let result = write_all(master.as_fd(), &bytes);
                    if answer {
                        written.pending.fetch_sub(bytes.len(), Ordering::AcqRel);
                    }
                    if result.is_err() {
                        break;
                    }
                }
            });
        if let Err(error) = spawned {
            log::error!("cannot start the terminal writer thread: {error}");
        }
        PtyWriter { queue, answers }
    }

    /// Queues `bytes` and returns at once. Does nothing once the program is gone.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if !bytes.is_empty() {
            let _ = self.queue.send(Queued {
                bytes,
                answer: false,
            });
        }
    }

    /// Queues the answer to something the program asked, and returns at once. What the
    /// user types is kept for the program however long it takes; answers are not:
    /// while [`MAX_PENDING_ANSWERS`] bytes of them still wait to be read, this one is
    /// dropped. Returns whether it was queued.
    pub fn answer(&self, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let fits = self
            .answers
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |pending| {
                (pending < MAX_PENDING_ANSWERS).then_some(pending + bytes.len())
            })
            .is_ok();
        if !fits {
            if !self.answers.dropped.swap(true, Ordering::Relaxed) {
                log::warn!(
                    "the program asks questions without reading the answers; \
                     answers are dropped while {MAX_PENDING_ANSWERS} bytes of them wait"
                );
            }
            return false;
        }
        let length = bytes.len();
        let queued = Queued {
            bytes: bytes.into(),
            answer: true,
        };
        if self.queue.send(queued).is_err() {
            // The writer's thread has ended, and with it the counting.
            self.answers.pending.fetch_sub(length, Ordering::AcqRel);
        }
        true
    }
}

fn write_all(fd: BorrowedFd<'_>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        match written {
            1.. => bytes = &bytes[written as usize..],
            0 => return Err(io::ErrorKind::WriteZero.into()),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn get<'a>(out: &'a [(String, String)], k: &str) -> Option<&'a str> {
        out.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    fn sh_opts(script: &str) -> SpawnOptions {
        SpawnOptions {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            env: Vec::new(),
            unset: Vec::new(),
            size: PtySize {
                cols: 80,
                rows: 24,
                cell_width: 9,
                cell_height: 18,
            },
        }
    }

    fn sh(script: &str) -> Pty {
        Pty::spawn(&sh_opts(script)).unwrap()
    }

    /// Reads what the child writes for as long as `more` wants, until the child closes
    /// the terminal or `secs` pass.
    fn read_while(pty: &Pty, secs: u64, mut more: impl FnMut(&[u8]) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let fd = pty.master.as_raw_fd();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while more(&out) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let mut fds = [libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, remaining.as_millis() as i32) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if ready <= 0 {
                break;
            }
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Everything the child writes until it closes the terminal or `secs` pass.
    fn read_all(pty: &Pty, secs: u64) -> String {
        read_while(pty, secs, |_| true)
    }

    /// Reads until the child has written `needle`.
    fn read_until(pty: &Pty, needle: &str, secs: u64) -> String {
        let out = read_while(pty, secs, |seen| {
            !String::from_utf8_lossy(seen).contains(needle)
        });
        assert!(out.contains(needle), "never saw {needle:?} in {out:?}");
        out
    }

    /// The child's exit code, once it has exited; `None` if it is still running after `secs`.
    fn exit_within(child: &mut Child, secs: u64) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(exit_code(status));
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Reads the child's output to the end, the way the session's reader does, then
    /// collects its exit code. In that order: a program cannot always finish exiting
    /// while its output is still unread.
    fn finish(pty: &mut Pty) -> (String, i32) {
        let out = read_all(pty, 10);
        let code = exit_within(&mut pty.child, 10);
        (
            out.clone(),
            code.unwrap_or_else(|| panic!("child still running; output: {out:?}")),
        )
    }

    // ---- environment ----

    #[test]
    fn child_env_sets_identity_and_locale() {
        let out = child_env(
            env(&[("HOME", "/h"), ("TERM", "dumb")]),
            Some("es_ES"),
            &[],
            &[],
        );
        assert_eq!(get(&out, "TERM"), Some("xterm-256color"));
        assert_eq!(get(&out, "COLORTERM"), Some("truecolor"));
        assert_eq!(get(&out, "TERM_PROGRAM"), Some("termy"));
        assert_eq!(
            get(&out, "TERM_PROGRAM_VERSION"),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(get(&out, "HOME"), Some("/h"));
        assert_eq!(get(&out, "LANG"), Some("es_ES.UTF-8"));
    }

    #[test]
    fn child_env_removes_other_terminals() {
        let leaked = [
            "ITERM_SESSION_ID",
            "ITERM_PROFILE",
            "TERM_SESSION_ID",
            "LC_TERMINAL",
            "LC_TERMINAL_VERSION",
            "KITTY_WINDOW_ID",
            "GHOSTTY_RESOURCES_DIR",
            "WEZTERM_PANE",
            "ALACRITTY_WINDOW_ID",
            "VTE_VERSION",
            "TMUX",
            "TMUX_PANE",
            "COLORFGBG",
        ];
        let mut parent = env(&[("PATH", "/bin")]);
        parent.extend(leaked.iter().map(|k| (k.to_string(), "x".to_string())));
        let out = child_env(parent, None, &[], &[]);
        for k in leaked {
            assert_eq!(get(&out, k), None, "{k} leaked");
        }
        assert_eq!(get(&out, "PATH"), Some("/bin"));
    }

    #[test]
    fn child_env_locale_rules() {
        assert_eq!(
            get(&child_env(env(&[]), None, &[], &[]), "LANG"),
            Some("en_US.UTF-8")
        );
        assert_eq!(
            get(
                &child_env(env(&[("LANG", "ca_ES.UTF-8")]), Some("en_US"), &[], &[]),
                "LANG"
            ),
            Some("ca_ES.UTF-8")
        );
        assert_eq!(
            get(
                &child_env(env(&[("LC_ALL", "C")]), Some("en_US"), &[], &[]),
                "LANG"
            ),
            None
        );
        assert_eq!(
            get(
                &child_env(env(&[("LC_CTYPE", "UTF-8")]), Some("en_US"), &[], &[]),
                "LANG"
            ),
            None
        );
    }

    #[test]
    fn child_env_unset_and_extra() {
        let parent = env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_X", "1"), ("KEEP", "1")]);
        let out = child_env(
            parent,
            None,
            &["CLAUDECODE".into(), "CLAUDE_CODE_*".into()],
            &env(&[("TERM", "foo"), ("NEW", "v")]),
        );
        assert_eq!(
            (
                get(&out, "CLAUDECODE"),
                get(&out, "CLAUDE_CODE_X"),
                get(&out, "KEEP")
            ),
            (None, None, Some("1"))
        );
        assert_eq!(
            (get(&out, "TERM"), get(&out, "NEW")),
            (Some("foo"), Some("v"))
        );
    }

    #[test]
    fn child_env_removes_more_identity_and_has_no_duplicates() {
        let parent = env(&[
            ("STY", "1.pts"),
            ("ZELLIJ", "0"),
            ("ZELLIJ_SESSION_NAME", "x"),
            ("__CFBundleIdentifier", "com.googlecode.iterm2"),
            ("TERM_PROGRAM", "iTerm.app"),
            ("TERM_PROGRAM_VERSION", "3.5"),
            ("TERMINFO_DIRS", "/keep"),
            ("LANG", ""),
        ]);
        let out = child_env(parent, None, &[], &[]);
        for gone in [
            "STY",
            "ZELLIJ",
            "ZELLIJ_SESSION_NAME",
            "__CFBundleIdentifier",
        ] {
            assert_eq!(get(&out, gone), None, "{gone}");
        }
        assert_eq!(get(&out, "TERM_PROGRAM"), Some("termy"));
        assert_eq!(get(&out, "TERMINFO_DIRS"), Some("/keep"));
        // An empty LANG counts as no locale at all.
        assert_eq!(get(&out, "LANG"), Some("en_US.UTF-8"));
        let mut names: Vec<&str> = out.iter().map(|(name, _)| name.as_str()).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "duplicate variable in {out:?}");
    }

    // ---- locale and shell lookup ----

    #[test]
    fn the_locale_is_looked_up_only_when_no_variable_survives() {
        let asked = std::cell::Cell::new(0);
        let lookup = || {
            asked.set(asked.get() + 1);
            Some("ca_ES".to_owned())
        };
        let out = child_env_with(env(&[("LANG", "en_GB.UTF-8")]), lookup, &[], &[]);
        assert_eq!((get(&out, "LANG"), asked.get()), (Some("en_GB.UTF-8"), 0));
        // Dropping the inherited variable leaves none, so the system's locale is wanted.
        let unset = ["LANG".to_owned()];
        let out = child_env_with(env(&[("LANG", "en_GB.UTF-8")]), lookup, &unset, &[]);
        assert_eq!((get(&out, "LANG"), asked.get()), (Some("ca_ES.UTF-8"), 1));
    }

    #[test]
    fn locale_identifiers_become_posix_names() {
        assert_eq!(posix_locale("en_US").as_deref(), Some("en_US"));
        assert_eq!(posix_locale("es_ES@rg=eszzzz").as_deref(), Some("es_ES"));
        assert_eq!(posix_locale("en-GB").as_deref(), Some("en_GB"));
        assert_eq!(posix_locale("zh-Hans_CN").as_deref(), Some("zh_CN"));
        assert_eq!(posix_locale("zh_Hant_TW").as_deref(), Some("zh_TW"));
        assert_eq!(posix_locale("es_419"), None);
        assert_eq!(posix_locale("en"), None);
        assert_eq!(posix_locale(""), None);
        assert_eq!(posix_locale("../../etc"), None);
    }

    #[test]
    fn locale_existence_is_checked_against_the_system() {
        assert!(locale_exists("en_US"));
        assert!(!locale_exists("xx_YY"));
        if let Some(locale) = system_locale() {
            assert!(locale_exists(&locale), "{locale}");
        }
    }

    #[test]
    fn login_shell_prefers_the_environment() {
        assert_eq!(
            login_shell_from(Some("/bin/bash"), Some("/bin/zsh")),
            "/bin/bash"
        );
        assert_eq!(login_shell_from(Some(""), Some("/opt/fish")), "/opt/fish");
        assert_eq!(login_shell_from(None, Some("/opt/fish")), "/opt/fish");
        assert_eq!(login_shell_from(None, None), "/bin/zsh");
        assert_eq!(login_shell_from(None, Some("")), "/bin/zsh");
        assert!(std::path::Path::new(&login_shell()).exists());
    }

    // ---- spawning ----

    #[test]
    fn spawn_gives_the_child_a_tty_with_size_and_env() {
        let mut pty = sh("stty size; printf '%s|%s|' \"$TERM\" \"$TERM_PROGRAM\"; tty");
        let (out, code) = finish(&mut pty);
        assert!(out.contains("24 80"), "{out}");
        assert!(out.contains("xterm-256color|termy|/dev/ttys"), "{out}");
        assert_eq!(code, 0);
    }

    #[test]
    fn spawn_honours_cwd() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let pty = Pty::spawn(&SpawnOptions {
            cwd: Some(dir.clone()),
            ..sh_opts("pwd -P")
        })
        .unwrap();
        assert!(read_all(&pty, 5).contains(dir.to_str().unwrap()));
    }

    #[test]
    fn spawn_falls_back_to_home_when_cwd_is_missing() {
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap())
            .canonicalize()
            .unwrap();
        let pty = Pty::spawn(&SpawnOptions {
            cwd: Some("/no/such/directory".into()),
            ..sh_opts("pwd -P")
        })
        .unwrap();
        let out = read_all(&pty, 5);
        assert!(out.contains(home.to_str().unwrap()), "{out}");
    }

    #[test]
    fn spawn_applies_env_and_unset() {
        let pty = Pty::spawn(&SpawnOptions {
            env: env(&[("TERMY_TEST_VAR", "yes")]),
            unset: vec!["HOME".into()],
            ..sh_opts("printf '%s|%s|' \"$TERMY_TEST_VAR\" \"${HOME-unset}\"")
        })
        .unwrap();
        let out = read_all(&pty, 5);
        assert!(out.contains("yes|unset|"), "{out}");
    }

    #[test]
    fn child_has_a_controlling_terminal_in_utf8_mode() {
        let pty = sh("echo ctty-ok > /dev/tty; stty -a");
        let out = read_all(&pty, 5);
        assert!(out.contains("ctty-ok"), "{out}");
        assert!(out.contains(" iutf8") && !out.contains("-iutf8"), "{out}");
    }

    #[test]
    fn interrupt_character_reaches_the_child() {
        let mut pty = sh("sleep 30");
        PtyWriter::new(pty.master.clone()).write(&b"\x03"[..]);
        let (echo, code) = finish(&mut pty);
        assert_eq!(code, 128 + 2);
        assert!(echo.contains("^C"), "{echo:?}");
    }

    #[test]
    fn child_sees_only_the_terminal_among_our_descriptors() {
        // What any child of this test process sees (0, 1, 2 and whatever the test runner
        // itself leaked), compared with what a child on a terminal sees. Other tests
        // start programs at the same time, and the standard library's own pipes are
        // inheritable for an instant after they are made, so a single comparison can be
        // off by a descriptor that has nothing to do with the terminal. A descriptor
        // this module leaked would be there every time.
        let list = "ls /dev/fd | tr '\\n' ' '";
        let mut last = (String::new(), String::new());
        for _ in 0..20 {
            let baseline = std::process::Command::new("/bin/sh")
                .args(["-c", list])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output()
                .unwrap();
            let baseline = String::from_utf8_lossy(&baseline.stdout).trim().to_string();
            let seen = read_all(&sh(list), 5).trim().to_string();
            if seen == baseline {
                return;
            }
            last = (seen, baseline);
        }
        panic!(
            "on a terminal the child sees {:?}, otherwise {:?}",
            last.0, last.1
        );
    }

    #[test]
    fn descriptors_without_close_on_exec_stay_with_us() {
        // In a process of its own: while such a descriptor is open, any program
        // another test starts would get it.
        let scenario = "pty::tests::scenario_a_descriptor_without_close_on_exec";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", scenario, "--ignored"])
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success() && report.contains("1 passed"),
            "{report}"
        );
    }

    #[test]
    #[ignore = "run in a process of its own by descriptors_without_close_on_exec_stay_with_us"]
    fn scenario_a_descriptor_without_close_on_exec() {
        // As AppKit and Metal leave some: a descriptor without the flag, far from
        // the ones a child opens for itself.
        // SAFETY: a path that ends in a nul, and flags of `open`.
        let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
        assert!(null >= 0);
        // SAFETY: copies a live descriptor of our own to one from 100 up.
        let far = unsafe { libc::fcntl(null, libc::F_DUPFD, 100) };
        assert!(far >= 100);
        let seen = read_all(&sh("ls /dev/fd | tr '\\n' ' '"), 5);
        let listed: Vec<&str> = seen.split_whitespace().collect();
        assert!(
            !listed.contains(&far.to_string().as_str()),
            "the program got {far}: {seen}"
        );
        // SAFETY: closes the two descriptors this test opened, once each.
        unsafe {
            libc::close(far);
            libc::close(null);
        }
    }

    #[test]
    fn terminal_descriptors_are_close_on_exec() {
        let close_on_exec = |fd: BorrowedFd<'_>| {
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            flags != -1 && flags & libc::FD_CLOEXEC != 0
        };
        let (master, slave) = open_pty(sh_opts("").size).unwrap();
        assert!(close_on_exec(master.as_fd()) && close_on_exec(slave.as_fd()));
        assert!(close_on_exec(sh("exit 0").master.as_fd()));
    }

    #[test]
    fn pipe_ends_are_close_on_exec_and_connected() {
        let (read_end, write_end) = pipe().unwrap();
        for end in [&read_end, &write_end] {
            let flags = unsafe { libc::fcntl(end.as_raw_fd(), libc::F_GETFD) };
            assert!(flags != -1 && flags & libc::FD_CLOEXEC != 0);
        }
        write_all(write_end.as_fd(), b"x").unwrap();
        let mut byte = [0u8; 1];
        let read = unsafe { libc::read(read_end.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
        assert_eq!((read, byte), (1, *b"x"));
    }

    const MASTER_FLAGS: c_int = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;

    #[test]
    fn a_new_terminal_has_a_slave_node() {
        let (_master, name) = open_master(MASTER_FLAGS, slave_node_exists).unwrap();
        assert!(name.to_str().unwrap().starts_with("/dev/ttys"), "{name:?}");
        assert!(slave_node_exists(&name));
        assert!(!slave_node_exists(c"/dev/ttys-no-such-terminal"));
    }

    #[test]
    fn a_master_without_a_slave_node_is_replaced() {
        let seen = std::cell::RefCell::new(Vec::new());
        let third_one_has_it = |name: &CStr| {
            seen.borrow_mut().push(name.to_owned());
            seen.borrow().len() == 3 && slave_node_exists(name)
        };
        let (_master, name) = open_master(MASTER_FLAGS, third_one_has_it).unwrap();
        let seen = seen.into_inner();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[2], name);
        // The rejected ones were still open, so each try got a terminal of its own.
        assert!(
            seen[0] != seen[1] && seen[1] != seen[2] && seen[0] != seen[2],
            "{seen:?}"
        );
    }

    #[test]
    fn opening_gives_up_when_no_master_has_a_slave_node() {
        let checked = std::cell::Cell::new(0);
        let error = open_master(MASTER_FLAGS, |_| {
            checked.set(checked.get() + 1);
            false
        })
        .unwrap_err();
        assert_eq!(checked.get(), 8);
        assert!(error.to_string().contains("device node"), "{error}");
    }

    /// `fork` on macOS kills the child, before it can run anything, when another thread
    /// is at that moment making the process's first call into the system's notification
    /// library (the first `getpwuid`, `localtime` or CoreFoundation call makes it).
    /// Starting a program must leave that first call behind us. Only a new process
    /// still has it ahead, so the scenario below runs in processes of its own.
    #[test]
    fn forks_survive_a_first_use_of_system_services_on_another_thread() {
        const RUNS: usize = 30;
        let scenario = "pty::tests::scenario_first_use_of_system_services_during_forks";
        let failed: Vec<String> = (0..RUNS)
            .filter_map(|_| {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", scenario, "--ignored"])
                    .output()
                    .unwrap();
                let report = String::from_utf8_lossy(&output.stdout).into_owned();
                let passed = output.status.success() && report.contains("1 passed");
                (!passed).then_some(report)
            })
            .collect();
        assert!(
            failed.is_empty(),
            "{} of {RUNS} runs failed; the first:\n{}",
            failed.len(),
            failed[0]
        );
    }

    #[test]
    #[ignore = "run in a process of its own by forks_survive_a_first_use_of_system_services_on_another_thread"]
    fn scenario_first_use_of_system_services_during_forks() {
        // What Termy does before anything else can fork: start a program.
        assert_eq!(finish(&mut sh("exit 7")).1, 7);

        let first_use = std::thread::spawn(|| {
            // Lands somewhere inside the burst of forks below, differently each run.
            let wait = Duration::from_micros(u64::from(std::process::id() % 12) * 100);
            let until = Instant::now() + wait;
            while Instant::now() < until {
                std::hint::spin_loop();
            }
            login_shell()
        });
        let children: Vec<libc::pid_t> = (0..24)
            .map(|_| unsafe {
                let pid = libc::fork();
                if pid == 0 {
                    libc::_exit(0);
                }
                pid
            })
            .collect();
        first_use.join().unwrap();
        let killed = children
            .into_iter()
            .filter(|&pid| {
                let mut status = 0;
                unsafe { libc::waitpid(pid, &mut status, 0) };
                libc::WIFSIGNALED(status)
            })
            .count();
        assert_eq!(killed, 0, "children were killed inside fork()");
    }

    /// Programs started at the same moment from different threads must not keep each
    /// other from exiting: a program cannot finish exiting while its terminal is open
    /// elsewhere and holds unread output, here the echoed "^C". Alone with its terminal
    /// it can after 0.6 s, the time the kernel gives that output to be read.
    ///
    /// `sleep` is started without a shell on purpose. A shell opens `/dev/tty` as it
    /// starts, and from then on the kernel waits for the output without limit. With a
    /// shell the programs would only exit if the interrupt reached each shell before
    /// it had got that far: on an idle machine it does, on a busy one it does not.
    #[test]
    fn programs_started_together_can_all_exit_with_unread_output() {
        const THREADS: usize = 12;
        const ROUNDS: usize = 2;
        let start = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let start = start.clone();
                std::thread::spawn(move || {
                    let sleep = SpawnOptions {
                        program: "/bin/sleep".into(),
                        args: vec!["30".into()],
                        ..sh_opts("")
                    };
                    let mut codes = Vec::new();
                    for _ in 0..ROUNDS {
                        start.wait();
                        let mut pty = Pty::spawn(&sleep).unwrap();
                        PtyWriter::new(pty.master.clone()).write(&b"\x03"[..]);
                        codes.push(exit_within(&mut pty.child, 5));
                    }
                    codes
                })
            })
            .collect();
        let codes: Vec<Option<i32>> = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(codes, vec![Some(128 + 2); THREADS * ROUNDS]);
    }

    #[test]
    fn answers_are_not_kept_without_limit_for_a_program_that_is_not_reading() {
        // In raw mode the terminal keeps input for the program rather than discard it,
        // about a kilobyte; the rest waits in the writer's queue.
        let pty = sh("stty raw -echo; printf GO; sleep 30");
        read_until(&pty, "GO", 5);
        let writer = PtyWriter::new(pty.master.clone());
        let answer = vec![b'x'; 64 * 1024];
        // Four megabytes are offered.
        let kept = (0..64).filter(|_| writer.answer(answer.clone())).count();
        assert_eq!(kept * answer.len(), MAX_PENDING_ANSWERS);
    }

    #[test]
    fn what_is_typed_gets_through_while_answers_are_being_dropped() {
        // Deaf for a second, then it prints its input less the answers, which are all `x`.
        let pty = sh(
            "stty raw -echo; printf GO; sleep 1; exec perl -e '$| = 1; while (read(STDIN, $c, 1)) { print $c unless $c eq \"x\" }'",
        );
        read_until(&pty, "GO", 5);
        let writer = PtyWriter::new(pty.master.clone());
        let answer = vec![b'x'; 64 * 1024];
        let kept = (0..64).filter(|_| writer.answer(answer.clone())).count();
        assert!(kept < 64, "{kept}");
        writer.write(&b"typed"[..]);
        // It comes after the answers that were kept; by then those have left the queue,
        read_until(&pty, "typed", 20);
        // so answers are taken again.
        assert!(writer.answer(answer));
    }

    #[test]
    fn output_written_just_before_exit_is_not_lost() {
        for round in 0..30 {
            let mut pty = sh("printf 'last-words'");
            let (out, code) = finish(&mut pty);
            assert!(out.contains("last-words"), "round {round}: {out:?}");
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn resize_changes_tty_size() {
        let pty = sh("read x; stty size");
        resize(
            pty.master.as_fd(),
            PtySize {
                cols: 100,
                rows: 30,
                cell_width: 9,
                cell_height: 18,
            },
        )
        .unwrap();
        PtyWriter::new(pty.master.clone()).write(&b"\n"[..]);
        assert!(read_all(&pty, 5).contains("30 100"));
    }

    #[test]
    fn exit_codes() {
        assert_eq!(finish(&mut sh("exit 7")).1, 7);
        assert_eq!(finish(&mut sh("kill -TERM $$")).1, 128 + 15);
    }

    #[test]
    fn hangup_ends_the_child() {
        let mut pty = sh("sleep 30");
        hangup(pty.child.id());
        assert_eq!(finish(&mut pty).1, 128 + 1);
    }

    #[test]
    fn large_write_does_not_block_caller() {
        let pty = sh("sleep 0.5; cat > /dev/null");
        let w = PtyWriter::new(pty.master.clone());
        let t = Instant::now();
        w.write(vec![b'x'; 1 << 20]);
        assert!(t.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn writer_survives_child_exit() {
        let mut pty = sh("exit 0");
        assert_eq!(finish(&mut pty).1, 0);
        let w = PtyWriter::new(pty.master.clone());
        w.write(vec![b'x'; 1 << 16]);
        w.write(&b"more"[..]);
        std::thread::sleep(Duration::from_millis(100)); // must not panic or abort the process
    }

    #[test]
    fn writes_arrive_in_order_from_every_clone() {
        let pty = sh("stty raw -echo; printf ready; head -c 6");
        read_until(&pty, "ready", 5);
        let first = PtyWriter::new(pty.master.clone());
        let second = first.clone();
        first.write(&b"ab"[..]);
        second.write(b"cd".to_vec());
        first.write(&b""[..]);
        first.write(&b"ef"[..]);
        assert_eq!(read_all(&pty, 5), "abcdef");
    }

    #[test]
    fn spawn_reports_missing_program() {
        let err = Pty::spawn(&SpawnOptions {
            program: "/no/such/program".into(),
            ..sh_opts("")
        })
        .unwrap_err();
        assert!(err.to_string().contains("/no/such/program"), "{err}");
    }
}
