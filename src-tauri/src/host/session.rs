use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::engine::{ChangeSink, Core};
use crate::model::ipc::{AppEvent, CommandError, LaunchInfo};
use crate::model::{AccountId, ThreadId};

const WINDOW_SHOW_DEADLINE: Duration = Duration::from_secs(5);
const QUIT_DEADLINE: Duration = Duration::from_secs(10);

pub trait Host: Send + Sync {
    fn show_window(&self);
    fn emit(&self, event: AppEvent);
    fn exit(&self);
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum QuitPhase {
    #[default]
    Running,
    Quitting,
    Exited,
}

#[derive(Default)]
struct State {
    shown: bool,
    connected: bool,
    quit: QuitPhase,
}

struct SessionInner {
    handle: tokio::runtime::Handle,
    core: Arc<Core>,
    host: Box<dyn Host>,
    state: Mutex<State>,
    show_cancel: CancellationToken,
    quit_cancel: CancellationToken,
    exited_notify: Notify,
}

#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session").finish_non_exhaustive()
    }
}

impl Session {
    #[must_use]
    pub fn new(core: Arc<Core>, host: Box<dyn Host>) -> Self {
        let handle = tokio::runtime::Handle::current();
        let session = Self {
            inner: Arc::new(SessionInner {
                handle,
                core,
                host,
                state: Mutex::new(State::default()),
                show_cancel: CancellationToken::new(),
                quit_cancel: CancellationToken::new(),
                exited_notify: Notify::new(),
            }),
        };

        let weak_events = Arc::downgrade(&session.inner);
        session
            .inner
            .core
            .set_change_sink(Some(ChangeSink::new(move |change| {
                if let Some(inner) = weak_events.upgrade() {
                    inner.host.emit(AppEvent::DbChanged(change));
                }
            })));

        let weak = Arc::downgrade(&session.inner);
        // Arm before spawning so advancing a manual clock immediately after
        // Session::new anchors the deadline at creation time and tracks busy
        // until show_window_once completes.
        let sleep = session.inner.core.sleep_tracked(WINDOW_SHOW_DEADLINE);
        let cancel = session.inner.show_cancel.clone();
        session.inner.handle.spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                _busy = sleep => {
                    if let Some(inner) = weak.upgrade() {
                        let s = Self { inner };
                        s.show_window_once();
                    }
                }
            }
        });

        session
    }

    #[must_use]
    pub fn core(&self) -> &Core {
        &self.inner.core
    }

    pub async fn connect(&self) -> Result<LaunchInfo, CommandError> {
        self.mark_connected_and_show();
        Ok(self.inner.core.connect().await?)
    }

    fn mark_connected_and_show(&self) {
        let should_show = {
            let mut st = self.inner.state.lock();
            st.connected = true;
            if st.shown {
                false
            } else {
                st.shown = true;
                true
            }
        };
        if should_show {
            self.inner.show_cancel.cancel();
            self.inner.host.show_window();
        }
    }

    fn show_window_once(&self) {
        let should_show = {
            let mut st = self.inner.state.lock();
            if st.shown || st.quit == QuitPhase::Exited {
                false
            } else {
                st.shown = true;
                true
            }
        };
        if should_show {
            self.inner.show_cancel.cancel();
            self.inner.host.show_window();
        }
    }

    #[must_use]
    pub fn focus(&self, focused: bool) -> Option<(AccountId, Option<ThreadId>)> {
        let target = self.inner.core.on_focus(focused);
        if let Some((account, thread)) = target {
            self.inner
                .host
                .emit(AppEvent::NotificationOpen { account, thread });
        }
        target
    }

    pub fn request_quit(&self) {
        let _ = self.start_quit();
    }

    #[must_use]
    pub fn on_exit_requested(&self) -> bool {
        self.start_quit()
    }

    fn start_quit(&self) -> bool {
        let connected = {
            let mut st = self.inner.state.lock();
            match st.quit {
                QuitPhase::Running => {
                    st.quit = QuitPhase::Quitting;
                    st.connected
                }
                QuitPhase::Quitting => return true,
                QuitPhase::Exited => return false,
            }
        };

        if !connected {
            let this = self.clone();
            self.inner.handle.spawn(async move {
                this.finish_exit(true).await;
            });
            return true;
        }

        self.inner.host.emit(AppEvent::QuitRequested);

        let this = self.clone();
        let sleep = self.inner.core.sleep_tracked(QUIT_DEADLINE);
        self.inner.handle.spawn(async move {
            tokio::select! {
                biased;
                () = this.inner.quit_cancel.cancelled() => {}
                _busy = sleep => {
                    this.finish_exit(true).await;
                }
            }
        });
        true
    }

    pub fn quit_now(&self) {
        let this = self.clone();
        self.inner.handle.spawn(async move {
            this.finish_exit(true).await;
        });
    }

    pub async fn terminate(&self) {
        self.finish_exit(false).await;
    }

    pub async fn wait_exited(&self) {
        loop {
            let notified = self.inner.exited_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.state.lock().quit == QuitPhase::Exited {
                return;
            }
            notified.await;
        }
    }

    pub fn perf_report(&self, action: &str, ms: f64, budget: f64) {
        let _ = &self.inner;
        if ms > budget {
            tracing::warn!(%action, ms, budget, "ui action exceeded perf budget");
        }
    }

    async fn finish_exit(&self, notify_host: bool) {
        let should_run = {
            let mut st = self.inner.state.lock();
            if st.quit == QuitPhase::Exited {
                false
            } else {
                st.quit = QuitPhase::Exited;
                true
            }
        };
        if !should_run {
            return;
        }
        let _busy = self.inner.core.enter_busy();
        self.inner.show_cancel.cancel();
        self.inner.quit_cancel.cancel();
        self.inner.core.stop().await;
        if notify_host {
            self.inner.host.exit();
        }
        self.inner.exited_notify.notify_waiters();
    }
}
