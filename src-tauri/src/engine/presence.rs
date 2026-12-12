use std::collections::{HashMap, HashSet};

use parking_lot::Mutex;

use crate::model::{DraftId, ThreadId};

const FLAG_OPEN: u8 = 1;
const FLAG_PREFETCH: u8 = 2;

#[derive(Debug, Default)]
pub(crate) struct Presence {
    open_drafts: HashSet<DraftId>,
    threads: HashMap<ThreadId, u8>,
}

impl Presence {
    pub(crate) fn open_draft(&mut self, draft: DraftId) {
        self.open_drafts.insert(draft);
    }

    pub(crate) fn close_draft(&mut self, draft: &DraftId) {
        self.open_drafts.remove(draft);
    }

    #[must_use]
    pub(crate) fn is_draft_open(&self, draft: &DraftId) -> bool {
        self.open_drafts.contains(draft)
    }

    pub(crate) fn watch_thread(&mut self, thread: ThreadId, open: bool) {
        let bit = if open { FLAG_OPEN } else { FLAG_PREFETCH };
        *self.threads.entry(thread).or_insert(0) |= bit;
    }

    pub(crate) fn unwatch_thread(&mut self, thread: ThreadId, open: bool) {
        let bit = if open { FLAG_OPEN } else { FLAG_PREFETCH };
        if let Some(flags) = self.threads.get_mut(&thread) {
            *flags &= !bit;
            if *flags == 0 {
                self.threads.remove(&thread);
            }
        }
    }

    #[must_use]
    pub(crate) fn open_threads(&self) -> HashSet<ThreadId> {
        self.threads
            .iter()
            .filter_map(|(&tid, &flags)| (flags & FLAG_OPEN != 0).then_some(tid))
            .collect()
    }

    #[must_use]
    pub(crate) fn watched_threads(&self) -> Vec<ThreadId> {
        self.threads.keys().copied().collect()
    }

    pub(crate) fn reset(&mut self) {
        self.open_drafts.clear();
        self.threads.clear();
    }
}

pub(crate) struct DraftOpenGuard<'a> {
    presence: &'a Mutex<Presence>,
    draft: Option<DraftId>,
}

impl<'a> DraftOpenGuard<'a> {
    pub(crate) fn enter(presence: &'a Mutex<Presence>, draft: DraftId) -> Self {
        presence.lock().open_draft(draft.clone());
        Self {
            presence,
            draft: Some(draft),
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.draft = None;
    }
}

impl Drop for DraftOpenGuard<'_> {
    fn drop(&mut self) {
        if let Some(draft) = self.draft.take() {
            self.presence.lock().close_draft(&draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_open_guard_rolls_back_unless_disarmed() {
        let presence = Mutex::new(Presence::default());
        let first = DraftId("d-1".to_owned());
        {
            let _guard = DraftOpenGuard::enter(&presence, first.clone());
            assert!(
                presence.lock().is_draft_open(&first),
                "guard marks draft open"
            );
        }
        assert!(
            !presence.lock().is_draft_open(&first),
            "dropping armed guard closes draft in presence"
        );

        let second = DraftId("d-2".to_owned());
        {
            let mut guard = DraftOpenGuard::enter(&presence, second.clone());
            guard.disarm();
        }
        assert!(
            presence.lock().is_draft_open(&second),
            "disarmed guard keeps draft open"
        );
    }
}
