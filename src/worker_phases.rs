use std::future::Future;
use std::time::Instant;

/// Run a named worker phase whose failure is recoverable — log the error and continue.
pub async fn run_recoverable<F, Fut>(name: &'static str, f: F)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let t = Instant::now();
    match f().await {
        Ok(()) => tracing::info!("[phase:{}] ok ({}ms)", name, t.elapsed().as_millis()),
        Err(e) => tracing::error!(
            "[phase:{}] failed (recoverable, {}ms): {:#}",
            name,
            t.elapsed().as_millis(),
            e
        ),
    }
}

/// Run a named worker phase whose failure is fatal — abort the cycle by returning Err.
pub async fn run_fatal<F, Fut>(name: &'static str, f: F) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let t = Instant::now();
    match f().await {
        Ok(()) => {
            tracing::info!("[phase:{}] ok ({}ms)", name, t.elapsed().as_millis());
            Ok(())
        }
        Err(e) => {
            tracing::error!(
                "[phase:{}] failed (fatal, {}ms): {:#}",
                name,
                t.elapsed().as_millis(),
                e
            );
            Err(e)
        }
    }
}

/// Decide whether a Navidrome scan is warranted this cycle: true if any phase
/// reported a nonzero count of library-visible file changes.
pub fn should_scan(change_counts: &[usize]) -> bool {
    change_counts.iter().any(|&c| c > 0)
}

/// Whether to request a podcast scan this cycle: something library-visible
/// changed, or an earlier scan is still owed (#78).
pub fn scan_due(change_counts: &[usize], owed: bool) -> bool {
    owed || should_scan(change_counts)
}

/// Whether a scan is still owed after this attempt. A deferred scan (Navidrome
/// was busy) or a failed request is retried next cycle; a started scan is done,
/// and a skipped one (no library ID configured) would never succeed.
pub fn scan_still_owed(outcome: &anyhow::Result<crate::common::navidrome::ScanOutcome>) -> bool {
    use crate::common::navidrome::ScanOutcome;
    match outcome {
        Ok(ScanOutcome::Started | ScanOutcome::Skipped) => false,
        Ok(ScanOutcome::Deferred) | Err(_) => true,
    }
}

/// Like `run_recoverable`, but for phases that report how many
/// library-visible files they changed. Returns 0 on error (already logged).
pub async fn run_recoverable_counted<F, Fut>(name: &'static str, f: F) -> usize
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<usize>>,
{
    let t = Instant::now();
    match f().await {
        Ok(n) => {
            tracing::info!(
                "[phase:{}] ok, {} changed ({}ms)",
                name,
                n,
                t.elapsed().as_millis()
            );
            n
        }
        Err(e) => {
            tracing::error!(
                "[phase:{}] failed (recoverable, {}ms): {:#}",
                name,
                t.elapsed().as_millis(),
                e
            );
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn recoverable_continues_after_failure() {
        let reached = Arc::new(AtomicBool::new(false));
        let reached2 = reached.clone();

        run_recoverable("failing_phase", || async {
            Err(anyhow::anyhow!("simulated failure"))
        })
        .await;

        // Code after the recoverable phase still executes
        reached2.store(true, Ordering::SeqCst);
        assert!(
            reached.load(Ordering::SeqCst),
            "execution must continue past a recoverable failure"
        );
    }

    #[tokio::test]
    async fn recoverable_succeeds_normally() {
        // Verifies run_recoverable completes without panicking on success
        run_recoverable("ok_phase", || async { Ok(()) }).await;
    }

    #[tokio::test]
    async fn fatal_propagates_error() {
        let result = run_fatal("failing_phase", || async {
            Err(anyhow::anyhow!("fatal failure"))
        })
        .await;
        assert!(result.is_err(), "fatal phase must propagate errors");
    }

    #[tokio::test]
    async fn fatal_returns_ok_on_success() {
        let result = run_fatal("ok_phase", || async { Ok(()) }).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn subsequent_phases_run_after_recoverable_failure() {
        let second_ran = Arc::new(AtomicBool::new(false));
        let second_ran2 = second_ran.clone();

        run_recoverable("phase_1", || async {
            Err(anyhow::anyhow!("phase 1 failed"))
        })
        .await;

        // Phase 2 runs regardless
        run_recoverable("phase_2", || async {
            second_ran2.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;

        assert!(
            second_ran.load(Ordering::SeqCst),
            "phase 2 must run after phase 1 recoverable failure"
        );
    }

    #[test]
    fn should_scan_false_when_no_changes() {
        assert!(!should_scan(&[0, 0, 0, 0]));
    }

    #[test]
    fn should_scan_true_when_any_phase_changed_files() {
        assert!(should_scan(&[0, 3, 0, 0]));
    }

    #[test]
    fn owed_scan_is_due_even_when_nothing_changed_this_cycle() {
        // A deferred scan must not wait for the next library-visible change (#78).
        assert!(scan_due(&[0, 0, 0, 0], true));
        assert!(scan_due(&[0, 2, 0, 0], false));
        assert!(!scan_due(&[0, 0, 0, 0], false));
    }

    #[test]
    fn deferred_or_failed_scan_stays_owed() {
        use crate::common::navidrome::ScanOutcome;
        assert!(scan_still_owed(&Ok(ScanOutcome::Deferred)));
        assert!(scan_still_owed(&Err(anyhow::anyhow!("connection refused"))));
    }

    #[test]
    fn started_or_skipped_scan_is_no_longer_owed() {
        // Skipped means no library ID is configured; owing it would retry forever.
        use crate::common::navidrome::ScanOutcome;
        assert!(!scan_still_owed(&Ok(ScanOutcome::Started)));
        assert!(!scan_still_owed(&Ok(ScanOutcome::Skipped)));
    }

    #[tokio::test]
    async fn recoverable_counted_returns_count_on_success() {
        let n = run_recoverable_counted("counted_ok", || async { Ok(5usize) }).await;
        assert_eq!(n, 5);
    }

    #[tokio::test]
    async fn recoverable_counted_returns_zero_on_error() {
        let n = run_recoverable_counted("counted_err", || async {
            Err(anyhow::anyhow!("simulated failure"))
        })
        .await;
        assert_eq!(n, 0);
    }
}
