use super::*;
use std::sync::{Arc, Mutex, mpsc};

fn assert_wallet_files_absent(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        assert!(!Path::new(&format!("{path}{suffix}")).exists());
    }
}

fn delete_wallet_files(path: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let file = format!("{path}{suffix}");
        if Path::new(&file).exists() {
            std::fs::remove_file(file).unwrap();
        }
    }
}

fn open_slipstream(path: &str) -> *mut SlipstreamHandle {
    let host = b"127.0.0.1";
    let handle = unsafe {
        zcashlc_slipstream_open(
            path.as_ptr(),
            path.len(),
            host.as_ptr(),
            host.len(),
            9067,
            false,
            NETWORK_ID_TESTNET,
            0,
        )
    };
    assert!(!handle.is_null());
    handle
}

#[test]
fn classic_summary_on_a_deleted_wallet_never_creates_files() {
    let (dir, path) = crate::voting::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
    delete_wallet_files(&path);
    // The URI spelling is what Swift supplies. Both forms must use a noncreating open.
    for spelling in [path.clone(), format!("file:{path}")] {
        let summary = unsafe {
            zcashlc_get_wallet_summary(
                spelling.as_ptr(),
                spelling.len(),
                NETWORK_ID_TESTNET,
                ffi::ConfirmationsPolicy::default(),
                std::ptr::null(),
                0,
            )
        };
        assert!(
            summary.is_null(),
            "a missing wallet is an error, not an empty summary"
        );
        assert!(zcashlc_last_error_length() > 0);
        assert_wallet_files_absent(&path);
    }
    assert!(dir.path().is_dir());
}

#[test]
fn synchronous_slipstream_summary_on_a_deleted_wallet_never_creates_files() {
    let (_dir, path) = crate::voting::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
    let handle = open_slipstream(&path);
    let authority = spend_authority::zcashlc_spend_authority_new();
    delete_wallet_files(&path);
    let summary = unsafe {
        zcashlc_slipstream_wallet_summary(handle, ffi::ConfirmationsPolicy::default(), authority)
    };
    assert!(
        summary.is_null(),
        "the first walk must report the missing wallet"
    );
    unsafe {
        zcashlc_slipstream_free(handle);
        spend_authority::zcashlc_spend_authority_free(authority);
    }
    assert_wallet_files_absent(&path);
}

#[test]
fn detached_summary_worker_released_after_handle_free_and_deletion_never_recreates_wallet() {
    let (_dir, path) = crate::voting::test_support::temp_wallet_db(NETWORK_ID_TESTNET);
    let handle = open_slipstream(&path);
    let authority = spend_authority::zcashlc_spend_authority_new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (finished_tx, finished_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    unsafe {
        // Prime the real cache, then force a boundary-triggered detached refresh.
        let summary = zcashlc_slipstream_wallet_summary(
            handle,
            ffi::ConfirmationsPolicy::default(),
            authority,
        );
        assert!(!summary.is_null());
        ffi::zcashlc_free_wallet_summary(summary);
        (*handle)
            .summary_cache
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .state = u8::MAX;
        (*handle).summary_refresh_test_hooks = Some(SummaryRefreshTestHooks {
            before_open: Arc::new(move || {
                entered_tx.send(()).unwrap();
                // Dropping the sender also releases the worker if the test unwinds.
                let _ = release_rx.lock().unwrap().recv();
            }),
            finished: Arc::new(move || {
                let _ = finished_tx.send(());
            }),
        });
        let cache = Arc::clone(&(*handle).summary_cache);
        let inflight = Arc::clone(&(*handle).summary_refresh_inflight);
        let summary = zcashlc_slipstream_wallet_summary(
            handle,
            ffi::ConfirmationsPolicy::default(),
            authority,
        );
        assert!(!summary.is_null());
        ffi::zcashlc_free_wallet_summary(summary);
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(inflight.load(std::sync::atomic::Ordering::SeqCst));

        // The worker owns only clones and has not opened the database when the handle is freed.
        zcashlc_slipstream_free(handle);
        spend_authority::zcashlc_spend_authority_free(authority);
        delete_wallet_files(&path);
        assert_wallet_files_absent(&path);
        release_tx.send(()).unwrap();
        finished_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();

        assert!(!inflight.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            cache.lock().unwrap().as_ref().unwrap().state,
            u8::MAX,
            "a failed read must not replace the previous cache entry"
        );
    }
    assert_wallet_files_absent(&path);
}

#[test]
fn recovery_and_hold_summary_reads_never_create_a_missing_wallet() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleted.db");
    assert!(read_unmined_spend_accounts(&path).is_err());
    let cache = Mutex::new(None);
    let (_, summary) = serve_wallet_summary(
        true,
        false,
        UpstreamKind::None,
        None,
        None,
        HoldLatch::Idle,
        std::time::Instant::now(),
        POST_FLIP_HOLD_CAP,
        &path,
        &cache,
        || Ok(ffi::WalletSummary::none()),
    )
    .unwrap();
    unsafe { ffi::zcashlc_free_wallet_summary(summary) };
    assert_wallet_files_absent(path.to_str().unwrap());
}
