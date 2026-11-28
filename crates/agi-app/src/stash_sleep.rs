//! Force a mailbox flush when macOS is about to sleep.
//!
//! Windows and Linux rely on the 30 s fallback and the exit path instead.

use std::ptr::NonNull;
use std::sync::mpsc;
use std::sync::Once;
use std::time::Duration;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSWorkspace, NSWorkspaceWillSleepNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue};

/// How long the sleep notification may wait for the last bundle to leave.
const SLEEP_FLUSH_WAIT: Duration = Duration::from_secs(3);

static INSTALLED: Once = Once::new();

/// Register `NSWorkspaceWillSleepNotification` once on the main thread.
pub fn install() {
    let Some(_mtm) = MainThreadMarker::new() else {
        tracing::warn!("stash: sleep observer needs the main thread");
        return;
    };
    INSTALLED.call_once(|| {
        unsafe {
            let center = NSNotificationCenter::defaultCenter();
            let workspace = NSWorkspace::sharedWorkspace();
            let block = RcBlock::new(|_notification: NonNull<NSNotification>| {
                // The runtime keeps running on its own threads. Waiting here is
                // what gives the last bundle a chance to leave before the lid
                // actually sleeps; a detached spawn returns while the PUT is
                // still queued.
                let (done, finished) = mpsc::channel();
                tauri::async_runtime::spawn(async move {
                    agi_mizar::stash::flush_all_on_exit().await;
                    let _ = done.send(());
                });
                let _ = finished.recv_timeout(SLEEP_FLUSH_WAIT);
            });
            let _observer = center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceWillSleepNotification),
                Some(&workspace),
                Some(NSOperationQueue::mainQueue().as_ref()),
                &block,
            );
            std::mem::forget(_observer);
            std::mem::forget(block);
        }
        tracing::debug!("stash: macOS will-sleep observer installed");
    });
}
