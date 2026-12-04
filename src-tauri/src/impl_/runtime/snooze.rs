use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::impl_::store::{Priority as StorePriority, ReadPool, StoreError, Writer};
use crate::spec::triage;

use super::events::Effect;
use super::mailbox::run_event;
use super::tasks::{Activity, Clock, Kick, WaitOutcome};
use super::writer_state::WriterState;

pub(crate) async fn wake_due_snoozes(
    writer: &Writer<WriterState>,
    clock: &Clock,
) -> Result<usize, StoreError> {
    let now = clock.now();
    writer
        .call(StorePriority::Sync, move |tx, state| {
            let due = tx.read().due_snoozes(now)?;
            let mut woken = 0usize;
            for (account, thread) in due {
                run_event(tx, state, false, |mail| triage::wake(mail, account, thread))?;
                woken += 1;
            }
            if woken > 0 {
                state.emit(Effect::RefreshBadge);
            }
            Ok(woken)
        })
        .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "snooze loop coordinates read pool, writer, clock, kick, activity, and cancellation"
)]
pub(crate) async fn run_snooze_loop(
    pool: Arc<ReadPool>,
    writer: Writer<WriterState>,
    clock: Clock,
    kick: Kick,
    activity: Activity,
    cancel: CancellationToken,
) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        #[expect(
            clippy::redundant_closure_for_method_calls,
            reason = "Db carries a lifetime so a closure is needed for ReadPool::with HRTB"
        )]
        let next = pool.with(|db| db.next_snooze()).ok().flatten();
        let guard = if let Some(at) = next {
            let now = clock.now();
            let ms = u64::try_from(at.0.saturating_sub(now.0)).unwrap_or(0);
            if ms == 0 {
                (Some(activity.enter()), None)
            } else {
                let (outcome, g) = kick
                    .wait_timeout(&clock, Duration::from_millis(ms), &activity, &cancel)
                    .await;
                if outcome == WaitOutcome::Cancelled {
                    return;
                }
                (None, g)
            }
        } else {
            let Some(g) = kick.wait(&activity, &cancel).await else {
                return;
            };
            (None, Some(g))
        };
        super::log_err("wake due snoozes", wake_due_snoozes(&writer, &clock).await);
        drop(guard);
    }
}
