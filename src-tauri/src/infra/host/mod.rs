#[cfg(feature = "web")]
pub mod web;

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::app::contract::{AppEvent, Command, CommandError, ErrorKind, LaunchInfo, Reply};
use crate::app::model::{AccountId, ThreadId};
use crate::app::usecases::lifecycle::{
    HostEffect, HostEvent, HostModel, QUIT_DEADLINE_MS, QuitPhase, WINDOW_SHOW_DEADLINE_MS, update,
};
use crate::infra::engine::{ChannelSink, Core, CoreError};

const WINDOW_SHOW_DEADLINE: Duration = Duration::from_millis(WINDOW_SHOW_DEADLINE_MS);
const QUIT_DEADLINE: Duration = Duration::from_millis(QUIT_DEADLINE_MS);

pub trait Host: Send + Sync {
    fn show_window(&self);
    fn emit(&self, event: AppEvent);
    fn exit(&self);
}

struct SessionInner {
    handle: tokio::runtime::Handle,
    core: Arc<Core>,
    host: Box<dyn Host>,
    model: Mutex<HostModel>,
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
                model: Mutex::new(HostModel::default()),
                show_cancel: CancellationToken::new(),
                quit_cancel: CancellationToken::new(),
                exited_notify: Notify::new(),
            }),
        };

        let weak = Arc::downgrade(&session.inner);
        let clock = session.inner.core.clock().clone();
        let cancel = session.inner.show_cancel.clone();
        session.inner.handle.spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = clock.sleep(WINDOW_SHOW_DEADLINE) => {
                    if let Some(inner) = weak.upgrade() {
                        let s = Self { inner };
                        s.step_spawning(HostEvent::WindowShowDeadline);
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

    pub fn connect(&self, sink: ChannelSink) -> Result<LaunchInfo, CommandError> {
        self.inner.core.set_channel(Some(sink));
        self.mark_connected_and_show();
        self.inner
            .core
            .connect()
            .map_err(CoreError::into_command_error)
    }

    pub fn mark_connected_and_show(&self) {
        self.step_spawning(HostEvent::Connected);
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
        self.step_spawning(HostEvent::QuitRequested);
    }

    pub fn quit_now(&self) {
        self.step_spawning(HostEvent::QuitNow);
    }

    pub async fn terminate(&self) {
        self.step_inline(HostEvent::ExternalTerminate).await;
    }

    pub async fn wait_exited(&self) {
        loop {
            let notified = self.inner.exited_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.model.lock().quit == QuitPhase::Exited {
                return;
            }
            notified.await;
        }
    }

    fn advance(&self, event: HostEvent) -> Vec<HostEffect> {
        let mut model = self.inner.model.lock();
        let (next, effects) = update(*model, event);
        *model = next;
        effects
    }

    fn step(&self, event: HostEvent) -> Option<bool> {
        let mut exit = None;
        for effect in self.advance(event) {
            match effect {
                HostEffect::CancelShowTimer => self.inner.show_cancel.cancel(),
                HostEffect::ShowWindow => self.inner.host.show_window(),
                HostEffect::EmitQuitRequested => self.inner.host.emit(AppEvent::QuitRequested),
                HostEffect::StartQuitTimer => {
                    let this = self.clone();
                    self.inner.handle.spawn(async move {
                        tokio::select! {
                            biased;
                            () = this.inner.quit_cancel.cancelled() => {}
                            () = this.inner.core.clock().sleep(QUIT_DEADLINE) => {
                                this.step_inline(HostEvent::QuitDeadline).await;
                            }
                        }
                    });
                }
                HostEffect::BeginExit { notify_host } => exit = Some(notify_host),
                HostEffect::RunExit { .. } => {}
            }
        }
        exit
    }

    fn step_spawning(&self, event: HostEvent) {
        if let Some(notify_host) = self.step(event) {
            let this = self.clone();
            self.inner.handle.spawn(async move {
                this.exit(notify_host).await;
            });
        }
    }

    async fn step_inline(&self, event: HostEvent) {
        if let Some(notify_host) = self.step(event) {
            self.exit(notify_host).await;
        }
    }

    async fn exit(&self, notify_host: bool) {
        let effects = self.advance(HostEvent::ExitStarted { notify_host });
        if !effects.contains(&HostEffect::RunExit { notify_host }) {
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

    pub async fn dispatch(&self, name: &str, args: Value) -> Result<Reply, CommandError> {
        let cmd = Command::parse(name, args).map_err(|message| CommandError {
            kind: ErrorKind::Other,
            message,
        })?;
        if let Command::QuitNow { reply } = cmd {
            self.quit_now();
            return encode(reply.send(()));
        }
        if let Command::PerfReport {
            action,
            ms,
            budget,
            reply,
        } = cmd
        {
            log_perf(&action, ms, budget);
            return encode(reply.send(()));
        }
        if matches!(cmd, Command::Connect { .. }) {
            self.mark_connected_and_show();
        }
        self.inner.core.dispatch(cmd).await
    }
}

fn encode(sent: Result<Reply, serde_json::Error>) -> Result<Reply, CommandError> {
    sent.map_err(|err| CoreError::internal(err.to_string()).into_command_error())
}

fn log_perf(action: &str, ms: f64, budget: f64) {
    if ms > budget {
        tracing::warn!(%action, ms, budget, "ui action exceeded perf budget");
    }
}
