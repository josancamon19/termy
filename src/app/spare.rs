//! A single unclaimed login shell. Its events stay in its own mailbox until a
//! tab claims it. There is no speculative window, renderer or rendering loop.

use super::*;
use std::sync::mpsc::{self, TryRecvError};

pub(super) struct Shell {
    pub session: Arc<Session>,
    pub mailbox: Arc<Mailbox>,
    #[cfg(feature = "automation")]
    pub log: Arc<termy::control::EventLog>,
    number: Arc<OnceLock<u64>>,
}

impl Shell {
    fn start(
        mut options: SessionOptions,
        proxy: Arc<OnceLock<EventLoopProxy<UserEvent>>>,
        capture: bool,
    ) -> Result<Self, String> {
        let number = Arc::new(OnceLock::new());
        let assigned = Arc::clone(&number);
        let mailbox = Arc::new(Mailbox::new(move || {
            if let (Some(proxy), Some(&id)) = (proxy.get(), assigned.get()) {
                let _ = proxy.send_event(UserEvent::Mail(id));
            }
        }));
        let mut sink: Arc<dyn EventSink> = mailbox.clone();
        #[cfg(feature = "automation")]
        let log = Arc::new(termy::control::EventLog::default());
        #[cfg(feature = "automation")]
        if capture {
            options.capture_raw = automation::CAPTURE;
            sink = Arc::new(automation::Both {
                mailbox: mailbox.clone(),
                log: log.clone(),
            });
        }
        #[cfg(not(feature = "automation"))]
        let _ = (&mut options, &mut sink, capture);
        let name = options.spawn.program.clone();
        let session = Session::spawn(options, sink)
            .map_err(|error| format!("cannot start {name}: {error}"))?;
        Ok(Self {
            session: Arc::new(session),
            mailbox,
            number,
            #[cfg(feature = "automation")]
            log,
        })
    }
}

impl App {
    fn capture(&self) -> bool {
        #[cfg(feature = "automation")]
        return self.socket.is_some();
        #[cfg(not(feature = "automation"))]
        false
    }

    pub(super) fn replenish(&mut self) {
        if self.spare.is_some()
            || !self.config.shell.prewarm
            || self.config.shell.new_tab_directory != NewTabDirectory::Home
        {
            return;
        }
        let Some(open) = self.tabs.current().and_then(|id| self.tabs.get(&id)) else {
            return;
        };
        let options =
            SessionOptions::for_window(&self.config, open.tab.session().size(), home(), None);
        // A custom command, a script or a command string may have side effects.
        // Only start interactive shells with a known, argument-free invocation.
        let program = Path::new(&options.spawn.program)
            .file_name()
            .and_then(|s| s.to_str());
        if !matches!(
            program,
            Some("zsh" | "sh" | "bash" | "fish" | "ksh" | "tcsh")
        ) || !options
            .spawn
            .args
            .iter()
            .all(|a| matches!(a.as_str(), "-l" | "--login" | "-i"))
        {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let proxy = self.proxy.clone();
        let capture = self.capture();
        let started = thread::Builder::new()
            .name("termy-prewarm".into())
            .spawn(move || {
                if let Ok(shell) = Shell::start(options, proxy, capture) {
                    let _ = tx.send(shell);
                }
            });
        if started.is_ok() {
            self.spare = Some(rx);
        }
    }

    pub(super) fn discard_spare(&mut self) {
        if let Some(rx) = self.spare.take() {
            // Dropping an unclaimed session can wait for the child.
            let _ = thread::Builder::new()
                .name("termy-discard".into())
                .spawn(move || drop(rx));
        }
    }

    pub(super) fn next_shell(
        &mut self,
        grid: PtySize,
        folder: Option<PathBuf>,
    ) -> Result<Shell, String> {
        let ready = match self.spare.as_ref().map(Receiver::try_recv) {
            Some(Ok(shell)) => {
                self.spare = None;
                if shell.session.exit_code().is_none() {
                    trace::step("prewarmed shell");
                    Some(shell)
                } else {
                    None
                }
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.spare = None;
                None
            }
            _ => None,
        };
        let shell = match ready {
            Some(shell) => shell,
            None => Shell::start(
                SessionOptions::for_window(&self.config, grid, folder, None),
                self.proxy.clone(),
                self.capture(),
            )?,
        };
        // Drain earlier events with tab.mail() after installing this number.
        let _ = shell.number.set(self.tabs.next_number());
        Ok(shell)
    }
}
