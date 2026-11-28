pub const WINDOW_SHOW_DEADLINE_MS: u64 = 5_000;
pub const QUIT_DEADLINE_MS: u64 = 10_000;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum QuitPhase {
    #[default]
    Running,
    Quitting,
    Exited,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HostModel {
    pub shown: bool,
    pub connected: bool,
    pub quit: QuitPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEvent {
    Connected,
    WindowShowDeadline,
    QuitRequested,
    QuitNow,
    QuitDeadline,
    ExternalTerminate,
    ExitStarted { notify_host: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEffect {
    CancelShowTimer,
    ShowWindow,
    EmitQuitRequested,
    StartQuitTimer,
    BeginExit { notify_host: bool },
    RunExit { notify_host: bool },
}

#[must_use]
pub fn update(mut model: HostModel, event: HostEvent) -> (HostModel, Vec<HostEffect>) {
    let effects = match event {
        HostEvent::Connected => {
            model.connected = true;
            show_once(&mut model)
        }
        HostEvent::WindowShowDeadline => {
            if model.quit == QuitPhase::Exited {
                Vec::new()
            } else {
                show_once(&mut model)
            }
        }
        HostEvent::QuitRequested => {
            if model.quit == QuitPhase::Running {
                model.quit = QuitPhase::Quitting;
                if model.connected {
                    vec![HostEffect::EmitQuitRequested, HostEffect::StartQuitTimer]
                } else {
                    vec![HostEffect::BeginExit { notify_host: true }]
                }
            } else {
                Vec::new()
            }
        }
        HostEvent::QuitNow | HostEvent::QuitDeadline => {
            vec![HostEffect::BeginExit { notify_host: true }]
        }
        HostEvent::ExternalTerminate => vec![HostEffect::BeginExit { notify_host: false }],
        HostEvent::ExitStarted { notify_host } => {
            if model.quit == QuitPhase::Exited {
                Vec::new()
            } else {
                model.quit = QuitPhase::Exited;
                vec![HostEffect::RunExit { notify_host }]
            }
        }
    };
    (model, effects)
}

fn show_once(model: &mut HostModel) -> Vec<HostEffect> {
    if model.shown {
        Vec::new()
    } else {
        model.shown = true;
        vec![HostEffect::CancelShowTimer, HostEffect::ShowWindow]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENTS: [HostEvent; 8] = [
        HostEvent::Connected,
        HostEvent::WindowShowDeadline,
        HostEvent::QuitRequested,
        HostEvent::QuitNow,
        HostEvent::QuitDeadline,
        HostEvent::ExternalTerminate,
        HostEvent::ExitStarted { notify_host: true },
        HostEvent::ExitStarted { notify_host: false },
    ];

    const SHOW: [HostEffect; 2] = [HostEffect::CancelShowTimer, HostEffect::ShowWindow];

    fn after(events: &[HostEvent]) -> HostModel {
        events
            .iter()
            .fold(HostModel::default(), |model, event| update(model, *event).0)
    }

    #[test]
    fn window_shows_once_on_connect_or_deadline_and_never_after_exit() {
        let (connected, fx) = update(HostModel::default(), HostEvent::Connected);
        assert!(connected.connected, "connect is recorded");
        assert_eq!(fx, SHOW, "first connect cancels the timer and shows");
        assert!(
            update(connected, HostEvent::WindowShowDeadline)
                .1
                .is_empty(),
            "deadline after connect shows nothing"
        );
        assert!(
            update(connected, HostEvent::Connected).1.is_empty(),
            "second connect shows nothing"
        );

        let (late, fx) = update(HostModel::default(), HostEvent::WindowShowDeadline);
        assert!(!late.connected, "deadline does not mark connected");
        assert_eq!(fx, SHOW, "deadline before connect shows the window");
        let (late_connected, fx) = update(late, HostEvent::Connected);
        assert!(
            late_connected.connected,
            "connect after deadline is recorded"
        );
        assert!(fx.is_empty(), "connect after deadline shows nothing more");

        let quitting = after(&[HostEvent::QuitRequested]);
        assert_eq!(
            update(quitting, HostEvent::WindowShowDeadline).1,
            SHOW,
            "deadline still shows while an exit has only been requested"
        );
        let exited = after(&[HostEvent::ExitStarted { notify_host: false }]);
        assert!(
            update(exited, HostEvent::WindowShowDeadline).1.is_empty(),
            "deadline shows nothing after exit"
        );
        assert_eq!(
            update(exited, HostEvent::Connected).1,
            SHOW,
            "a connect after exit still shows, as the session always did"
        );
    }

    #[test]
    fn quit_request_asks_a_connected_ui_and_exits_directly_without_one() {
        let (unconnected, fx) = update(HostModel::default(), HostEvent::QuitRequested);
        assert_eq!(unconnected.quit, QuitPhase::Quitting, "request is recorded");
        assert_eq!(
            fx,
            [HostEffect::BeginExit { notify_host: true }],
            "no ui to ask, so the exit begins"
        );

        let connected = after(&[HostEvent::Connected]);
        let (quitting, fx) = update(connected, HostEvent::QuitRequested);
        assert_eq!(quitting.quit, QuitPhase::Quitting, "request is recorded");
        assert_eq!(
            fx,
            [HostEffect::EmitQuitRequested, HostEffect::StartQuitTimer],
            "a connected ui is asked and the deadline starts"
        );
        assert!(
            update(quitting, HostEvent::QuitRequested).1.is_empty(),
            "a second request does nothing"
        );
        let exited = after(&[HostEvent::ExitStarted { notify_host: true }]);
        assert!(
            update(exited, HostEvent::QuitRequested).1.is_empty(),
            "a request after exit does nothing"
        );
    }

    #[test]
    fn every_exit_path_begins_an_exit_and_only_the_first_start_runs_it() {
        for (event, notify_host) in [
            (HostEvent::QuitNow, true),
            (HostEvent::QuitDeadline, true),
            (HostEvent::ExternalTerminate, false),
        ] {
            for start in [
                HostModel::default(),
                after(&[HostEvent::Connected, HostEvent::QuitRequested]),
                after(&[HostEvent::ExitStarted { notify_host: true }]),
            ] {
                let (next, fx) = update(start, event);
                assert_eq!(next, start, "{event:?} leaves the model alone");
                assert_eq!(
                    fx,
                    [HostEffect::BeginExit { notify_host }],
                    "{event:?} begins an exit"
                );
            }
        }

        let (exited, fx) = update(
            HostModel::default(),
            HostEvent::ExitStarted { notify_host: false },
        );
        assert_eq!(
            exited.quit,
            QuitPhase::Exited,
            "first start claims the exit"
        );
        assert_eq!(
            fx,
            [HostEffect::RunExit { notify_host: false }],
            "first start runs the exit with its own host flag"
        );
        assert!(
            update(exited, HostEvent::ExitStarted { notify_host: true })
                .1
                .is_empty(),
            "a later start runs nothing"
        );
    }

    fn check_sequence(events: &[HostEvent]) {
        let mut model = HostModel::default();
        let mut runs = 0;
        let mut shows = 0;
        let mut asks = 0;
        for event in events {
            let before = model;
            let (next, effects) = update(model, *event);
            assert!(
                next.quit >= before.quit,
                "quit phase moved back in {events:?}"
            );
            assert!(
                next.shown >= before.shown && next.connected >= before.connected,
                "shown or connected was cleared in {events:?}"
            );
            for effect in effects {
                match effect {
                    HostEffect::RunExit { .. } => runs += 1,
                    HostEffect::ShowWindow => {
                        shows += 1;
                        assert!(
                            *event == HostEvent::Connected || before.quit != QuitPhase::Exited,
                            "deadline showed a window after exit in {events:?}"
                        );
                    }
                    HostEffect::EmitQuitRequested => {
                        asks += 1;
                        assert!(before.connected, "asked an absent ui in {events:?}");
                    }
                    HostEffect::BeginExit { notify_host } => assert_eq!(
                        notify_host,
                        *event != HostEvent::ExternalTerminate,
                        "wrong host flag in {events:?}"
                    ),
                    HostEffect::CancelShowTimer | HostEffect::StartQuitTimer => {}
                }
            }
            model = next;
        }
        assert!(runs <= 1, "exit ran {runs} times in {events:?}");
        assert!(shows <= 1, "window shown {shows} times in {events:?}");
        assert!(asks <= 1, "ui asked {asks} times in {events:?}");
    }

    fn walk(prefix: &mut Vec<HostEvent>, depth: usize) {
        if depth == 0 {
            return;
        }
        for event in EVENTS {
            prefix.push(event);
            check_sequence(prefix);
            walk(prefix, depth - 1);
            prefix.pop();
        }
    }

    #[test]
    fn no_sequence_of_five_events_exits_twice_shows_twice_or_moves_back() {
        walk(&mut Vec::new(), 5);
    }
}
