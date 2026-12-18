//! How much memory a program can make Termy use through what it writes.
//!
//! Every allocation of this test binary is counted, so a test can say how far memory
//! rose while it ran. The tests take turns, each for all of its work: they share one
//! counter, and what one of them allocates would show in another's measurement.
//! The test harness cannot be made to wait its turn; see [`NOISE`].

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use termy::config::Config;
use termy::pty::{PtySize, SpawnOptions};
use termy::session::palette::Palette;
use termy::session::{Session, SessionOptions, replay};

/// The system's allocator, with a count of the bytes in use and of their highest mark.
struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);
static HIGHEST: AtomicUsize = AtomicUsize::new(0);

fn took(bytes: usize) {
    let in_use = IN_USE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    HIGHEST.fetch_max(in_use, Ordering::Relaxed);
}

// SAFETY: every request is passed to the system's allocator unchanged; this only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is the system allocator's own.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            took(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as above.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
            took(new_size);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: usize = 1024 * 1024;

/// More than the test harness allocates or frees on its own thread while a test
/// measures. Seen: a few hundred bytes, freed when another test ends at that moment.
const NOISE: usize = 64 * 1024;

/// A test's turn at the counter. Take it before anything else and keep it to the end.
fn turn() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How far the memory in use rose above where it was, at its highest, while `work` ran.
///
/// Returns once that memory has been given back. What `work` started may still be
/// winding down on other threads (a dropped session's are), and what they free would
/// lower the next test's measurement.
fn rise(_turn: &MutexGuard<'static, ()>, work: impl FnOnce()) -> usize {
    let before = IN_USE.load(Ordering::Relaxed);
    HIGHEST.store(before, Ordering::Relaxed);
    work();
    let rose = HIGHEST.load(Ordering::Relaxed).saturating_sub(before);
    let patience = Instant::now() + Duration::from_secs(10);
    loop {
        let kept = IN_USE.load(Ordering::Relaxed).saturating_sub(before);
        if kept < NOISE {
            return rose;
        }
        assert!(
            Instant::now() < patience,
            "{} KiB were not given back",
            kept / 1024
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Fails unless memory rose by less than `limit`. Says by how much either way; run with
/// `--nocapture` to see it.
#[track_caller]
fn assert_rose_less(rose: usize, limit: usize) {
    eprintln!(
        "memory rose by {} KiB (limit {} KiB)",
        rose / 1024,
        limit / 1024
    );
    assert!(rose < limit, "memory rose by {} MiB", rose / MIB);
}

/// A window title of 100,000 bytes, then 4096 requests to save the title: the most the
/// engine keeps. 128,678 bytes in all.
fn long_title_saved_over_and_over() -> Vec<u8> {
    let mut stream = b"\x1b]2;".to_vec();
    stream.extend(std::iter::repeat_n(b'A', 100_000));
    stream.push(0x07);
    for _ in 0..4096 {
        stream.extend_from_slice(b"\x1b[22;0t");
    }
    stream
}

#[test]
fn the_counter_sees_what_is_allocated() {
    let turn = turn();
    let rose = rise(&turn, || drop(std::hint::black_box(vec![0u8; 8 * MIB])));
    assert!((8 * MIB - NOISE..9 * MIB).contains(&rose), "{rose}");
}

#[test]
fn saved_titles_do_not_multiply_a_long_title() {
    let turn = turn();
    let stream = long_title_saved_over_and_over();
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    // 4096 saved titles of a kilobyte each, and what any engine sets aside at its start.
    assert_rose_less(rose, 12 * MIB);
}

#[test]
fn saved_titles_do_not_multiply_a_long_title_inside_a_synchronized_update() {
    // The engine sets such output aside and takes all of it in at the end of the update.
    let turn = turn();
    let mut stream = b"\x1b[?2026h".to_vec();
    stream.extend(long_title_saved_over_and_over());
    stream.extend_from_slice(b"\x1b[?2026l");
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    assert_rose_less(rose, 12 * MIB);
}

#[test]
fn a_window_title_that_never_ends_is_not_kept() {
    // Plain text after the start of a title belongs to the title until something ends it.
    let turn = turn();
    let mut stream = b"\x1b]0;".to_vec();
    stream.extend(std::iter::repeat_n(b'x', 24 * MIB));
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    assert_rose_less(rose, 8 * MIB);
}

/// A letter with an accent on it, then a hundred requests to repeat the character
/// before them 65,535 times each: 903 bytes for six and a half million accents on
/// the one letter.
fn accents_repeated() -> Vec<u8> {
    let mut stream = "e\u{301}".as_bytes().to_vec();
    for _ in 0..100 {
        stream.extend_from_slice(b"\x1b[65535b");
    }
    stream
}

#[test]
fn a_cell_does_not_keep_every_combining_character() {
    // The engine adds a character that has no width to the cell before the cursor,
    // however many that cell has: here, a letter and four million accents.
    let turn = turn();
    let mut stream = b"e".to_vec();
    for _ in 0..4_000_000 {
        stream.extend_from_slice("\u{301}".as_bytes());
    }
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    // What any engine sets aside at its start is a little over two of them.
    assert_rose_less(rose, 4 * MIB);
}

#[test]
fn repeating_a_combining_character_does_not_fill_a_cell() {
    let turn = turn();
    let stream = accents_repeated();
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    assert_rose_less(rose, 4 * MIB);
}

#[test]
fn combining_characters_inside_a_synchronized_update_are_counted_too() {
    // The engine sets such output aside and takes all of it in at the end of the update.
    let turn = turn();
    let mut stream = b"\x1b[?2026h".to_vec();
    stream.extend(accents_repeated());
    stream.extend_from_slice(b"\x1b[?2026l");
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    assert_rose_less(rose, 4 * MIB);
    // And one that is never ended: its time runs out instead.
    let mut stream = b"\x1b[?2026h".to_vec();
    stream.extend(accents_repeated());
    let rose = rise(&turn, || drop(replay(&stream, 80, 24, 0)));
    assert_rose_less(rose, 4 * MIB);
}

/// Runs a shell script in a session of its own until the screen shows `DONE`.
fn run_until_done(script: &str) {
    let (events, _received) = mpsc::channel();
    let options = SessionOptions {
        spawn: SpawnOptions {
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
        },
        scrollback: 0,
        palette: Palette::from_config(&Config::default().colors),
        cursor: Config::default().cursor,
        capture_raw: 0,
    };
    let session = Session::spawn(options, Arc::new(events)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !session.screen_text().contains("DONE") {
        assert!(Instant::now() < deadline, "the program never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn answers_nobody_reads_do_not_pile_up() {
    let turn = turn();
    // Three million questions from a program that takes none of the answers. In raw
    // mode the terminal keeps what it is sent for the program rather than discard it.
    let script =
        "stty raw -echo; yes \"$(printf '\\033[c')\" | head -c 12000000; printf DONE; sleep 5";
    let rose = rise(&turn, || run_until_done(script));
    assert_rose_less(rose, 10 * MIB);
}

#[test]
fn a_program_cannot_fill_a_cell_in_an_update_it_leaves_open() {
    let turn = turn();
    // A letter with an accent and a hundred requests to repeat the accent 65,535
    // times, in an update the program does not end: the session ends it when it
    // has been open too long, which is another way into the engine.
    let script = "printf '\\033[?2026he\\314\\201'; i=0; \
                  while [ $i -lt 100 ]; do printf '\\033[65535b'; i=$((i+1)); done; \
                  sleep 1; printf DONE; sleep 5";
    let rose = rise(&turn, || run_until_done(script));
    assert_rose_less(rose, 10 * MIB);
}
