use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Instant;

use jiff::ZonedDateTime;
use supermonkey_lib::db::ReadPool;
use supermonkey_lib::model::contacts::{contact_matches, is_excluded, rank};
use supermonkey_lib::model::query::Query;
use supermonkey_lib::model::{AccountId, Millis};

const SEARCH_BUDGET_MS: u128 = 100;
const AUTOCOMPLETE_BUDGET_MS: u128 = 50;

#[test]
#[ignore = "run explicitly against a fixture built by perf-fixture via SUPERMONKEY_PERF_DB"]
fn search_and_autocomplete_meet_latency_budgets() {
    let raw = std::env::var_os("SUPERMONKEY_PERF_DB")
        .expect("set SUPERMONKEY_PERF_DB to a perf-fixture database path");
    let path = PathBuf::from(raw);
    let pool = ReadPool::open(&path, NonZeroUsize::new(2).unwrap()).unwrap();
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "Db carries a lifetime so a closure is needed for ReadPool::with HRTB"
    )]
    let accounts = pool.with(|db| db.accounts()).unwrap();
    assert!(
        !accounts.is_empty(),
        "perf database must contain at least one account"
    );
    let first = accounts.into_iter().next().unwrap();
    let acct: AccountId = first.id;
    let identity = first.into_identity();
    let now: ZonedDateTime = "2026-11-02T15:00:00Z[UTC]".parse().unwrap();
    let now_ms = Millis(now.timestamp().as_millisecond());

    for raw_q in [
        "quarterly",
        "from:alice",
        "has:attachment invoice",
        "is:unread",
    ] {
        let parsed = Query::parse_search(raw_q, &now);
        let t0 = Instant::now();
        let hits = pool
            .with(|db| db.search_threads(acct, &parsed, &[]))
            .unwrap();
        let elapsed = t0.elapsed().as_millis();
        assert!(
            elapsed <= SEARCH_BUDGET_MS,
            "search {raw_q:?} took {elapsed}ms ({} hits), budget is {SEARCH_BUDGET_MS}ms",
            hits.len()
        );
    }

    for q in ["al", "car", "eng", "test"] {
        let t0 = Instant::now();
        let count = pool
            .with(|db| {
                let cands = db.contact_candidates(acct, q)?;
                let mut scored = Vec::new();
                for s in cands {
                    if !is_excluded(&s, &identity)
                        && let Some(span) = contact_matches(&s.name, &s.email, q)
                    {
                        scored.push((rank(&s, now_ms), s, span));
                    }
                }
                scored.sort_by(|a, b| a.0.cmp_desc(b.0));
                scored.truncate(8);
                Ok::<_, supermonkey_lib::db::StoreError>(scored.len())
            })
            .unwrap();
        let elapsed = t0.elapsed().as_millis();
        assert!(
            elapsed <= AUTOCOMPLETE_BUDGET_MS,
            "autocomplete {q:?} took {elapsed}ms ({count} results), budget is {AUTOCOMPLETE_BUDGET_MS}ms"
        );
    }
}
