//! Conformance test suite per contract. Every implementation must pass it.
//!
//! An implementation crate runs a whole suite with one macro in its tests. Each case becomes
//! its own `#[tokio::test]`, so the crate needs `tokio` (`macros`, `rt`) as a dev-dependency:
//!
//! ```ignore
//! mola_conformance::resource_store_tests!(async || Some(Arc::new(MyStore::new())));
//! mola_conformance::resource_store_tests!(async || Some(Arc::new(MyStore::new())), history = 16);
//! mola_conformance::lease_tests!(async || Some(Arc::new(MyLease::new())));
//! ```
//!
//! The async closure runs once per case and returns the implementation to test, or `None`
//! to skip the case (for example when no database is configured). `history = n` adds the case
//! for stores that keep at most `n` changes; give it a store of its own, since it pushes out
//! other cases' history.

pub mod lease;
pub mod store;

use std::sync::atomic::{AtomicU64, Ordering};

/// Lowercase hex id, unique within the process and unlikely to repeat across runs, so cases
/// can share one backend.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!(
        "{:x}{:x}",
        nanos & 0xffff_ffff_ffff,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[doc(hidden)]
#[macro_export]
macro_rules! __cases {
    ($make:expr, $module:ident, [$($case:ident),* $(,)?]) => {
        $(
            #[tokio::test]
            async fn $case() {
                match ($make)().await {
                    Some(it) => $crate::$module::$case(it).await,
                    None => eprintln!("skipped: backend not configured"),
                }
            }
        )*
    };
}

/// Every ResourceStore case as a test, in a module named `resource_store_conformance`.
#[macro_export]
macro_rules! resource_store_tests {
    ($make:expr $(, history = $history:expr)? $(,)?) => {
        mod resource_store_conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::__cases!($make, store, [
                create_fills_metadata,
                create_existing_is_rejected,
                get_missing_is_none,
                invalid_object_is_rejected,
                update_checks_revision,
                concurrent_updates_one_wins,
                generation_follows_spec,
                delete_checks_revision,
                list_filters_by_kind_and_namespace,
                watch_continues_from_list,
                watch_replays_history,
            ]);

            $(
                #[tokio::test]
                async fn watch_from_compacted_revision_is_expired() {
                    match ($make)().await {
                        Some(it) => $crate::store::watch_from_compacted_revision_is_expired(it, $history).await,
                        None => eprintln!("skipped: backend not configured"),
                    }
                }
            )?
        }
    };
}

/// Every Lease case as a test, in a module named `lease_conformance`.
#[macro_export]
macro_rules! lease_tests {
    ($make:expr $(,)?) => {
        mod lease_conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::__cases!(
                $make,
                lease,
                [
                    one_holder_at_a_time,
                    reacquire_by_holder_keeps_token,
                    expired_lease_goes_to_next_holder,
                    renew_extends,
                    renew_after_expiry_is_lost,
                    release_frees_at_once,
                ]
            );
        }
    };
}
