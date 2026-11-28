use serde::{Deserialize, Serialize};

use super::{OutboxId, PinKind, SplitId, ThreadChange};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UndoAction {
    Mail {
        threads: Vec<ThreadChange>,
    },
    Send {
        outbox: OutboxId,
    },
    Pin {
        pin_kind: PinKind,
        value: String,
        previous: Option<SplitId>,
    },
}
