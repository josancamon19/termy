//! The config file watched: each save that changes it is reported once, however
//! the editor saves.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use termy::config::{Config, ConfigError, Watcher};

/// An empty folder of one test's own, gone again when the test is over.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("termy-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Report = Result<Config, ConfigError>;

fn watch(path: &Path) -> (Watcher, Receiver<Report>) {
    let (tell, told) = mpsc::channel();
    let watcher = Watcher::start(path, move |report| {
        let _ = tell.send(report);
    })
    .unwrap();
    (watcher, told)
}

fn next(told: &Receiver<Report>) -> Report {
    told.recv_timeout(Duration::from_secs(2)).expect("a report")
}

fn nothing(told: &Receiver<Report>) {
    if let Ok(report) = told.recv_timeout(Duration::from_millis(300)) {
        panic!("reported: {report:?}");
    }
}

fn size(text: f32) -> String {
    format!("[font]\nsize = {text:.1}\n")
}

#[test]
fn a_change_is_reported_once() {
    let scratch = Scratch::new("watch-once");
    std::fs::write(scratch.config(), size(14.0)).unwrap();
    let (_watcher, told) = watch(&scratch.config());
    nothing(&told);
    std::fs::write(scratch.config(), size(15.0)).unwrap();
    assert_eq!(next(&told).unwrap().font.size, 15.0);
    nothing(&told);
}

#[test]
fn every_way_of_saving_is_seen() {
    let scratch = Scratch::new("watch-every");
    let config = scratch.config();
    std::fs::write(&config, size(14.0)).unwrap();
    let (_watcher, told) = watch(&config);

    // Written aside and renamed over it, as vim and Zed save.
    let aside = scratch.0.join(".config.toml.swp");
    std::fs::write(&aside, size(16.0)).unwrap();
    std::fs::rename(&aside, &config).unwrap();
    assert_eq!(next(&told).unwrap().font.size, 16.0);
    nothing(&told);

    // Gone for a moment.
    std::fs::remove_file(&config).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    std::fs::write(&config, size(17.0)).unwrap();
    assert_eq!(next(&told).unwrap().font.size, 17.0);
    nothing(&told);

    // A burst of writes.
    for i in 0..20 {
        std::fs::write(&config, size(20.0 + i as f32)).unwrap();
    }
    let mut sizes = vec![next(&told).unwrap().font.size];
    while let Ok(report) = told.recv_timeout(Duration::from_millis(300)) {
        sizes.push(report.unwrap().font.size);
    }
    assert!(sizes.len() <= 3, "{sizes:?}");
    assert_eq!(sizes.last(), Some(&39.0));

    // Saved as it was.
    std::fs::write(&config, size(39.0)).unwrap();
    nothing(&told);

    // Added to.
    let mut text = size(39.0);
    text.push_str("[cursor]\nblink = true\n");
    std::fs::write(&config, text).unwrap();
    assert!(next(&told).unwrap().cursor.blink);
}

#[test]
fn a_broken_config_is_an_error_with_its_place() {
    let scratch = Scratch::new("watch-broken");
    std::fs::write(scratch.config(), size(14.0)).unwrap();
    let (_watcher, told) = watch(&scratch.config());
    std::fs::write(scratch.config(), "[font]\nsiz = 1\n").unwrap();
    let error = next(&told).unwrap_err();
    assert_eq!(error.line, Some(2), "{error}");
}

#[test]
fn bytes_that_are_not_text_are_an_error() {
    let scratch = Scratch::new("watch-bytes");
    std::fs::write(scratch.config(), size(14.0)).unwrap();
    let (_watcher, told) = watch(&scratch.config());
    std::fs::write(scratch.config(), [0xff, 0xfe]).unwrap();
    let error = next(&told).unwrap_err();
    assert!(error.message.contains("UTF-8"), "{error}");
}

#[test]
fn a_missing_folder_cannot_be_watched() {
    let started = Watcher::start(Path::new("/nonexistent/termy/config.toml"), |_| {});
    assert!(started.is_err());
}

#[test]
fn dropping_the_watcher_stops_it() {
    let scratch = Scratch::new("watch-drop");
    std::fs::write(scratch.config(), size(14.0)).unwrap();
    let (watcher, told) = watch(&scratch.config());
    drop(watcher);
    std::fs::write(scratch.config(), size(15.0)).unwrap();
    // Its thread has ended, and with it what it reported to.
    match told.recv_timeout(Duration::from_secs(2)) {
        Err(RecvTimeoutError::Disconnected) => {}
        other => panic!("still watching: {other:?}"),
    }
}
